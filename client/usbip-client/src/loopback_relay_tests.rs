use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;
use usbip_core::keyring::Identity;
use usbip_core::secure::{
    client_session, server_session, Mode, SecureReader, SecureWriter, Verdict, WireReader,
};
use zerocopy::FromZeros;

use super::*;

type ServerEnd = (SecureReader<OwnedReadHalf>, SecureWriter<OwnedWriteHalf>);

/// A relay for device 1-1, and the server's end of its encrypted connection.
async fn start() -> (RemoteDevice, ServerEnd, JoinHandle<UsbIpResult<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let (mut server, _) = listener.accept().await.unwrap();
    let (us, them) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let session = client_session(&mut client, &us, Mode::Encrypted, |_| Ok(()));
    let (client_keys, server_keys) = tokio::join!(session, async {
        // The server reads the request header to tell the protocols apart.
        server.read_exact(&mut [0u8; 8]).await.unwrap();
        server_session(&mut server, &them, |_, _| Ok(Verdict::Accepted)).await
    });
    let (read, write) = client.into_split();
    let (from_server, to_server) = client_keys.unwrap().wrap(read, write);
    let from_server = WireReader::Secure(Box::new(from_server));
    let to_server = WireWriter::Secure(Box::new(to_server));
    let (read, write) = server.into_split();

    let mut entry = UsbIpDeviceEntry::new_zeroed();
    entry.set_busid("1-1");
    entry.busnum.set(1);
    entry.devnum.set(4);
    let relay = LoopbackRelay::bind(&entry).await.unwrap();
    let address = relay.address().clone();
    let task = tokio::spawn(relay.run(from_server, to_server));
    (address, server_keys.unwrap().0.wrap(read, write), task)
}

async fn connect(address: &RemoteDevice) -> TcpStream {
    TcpStream::connect((address.host.as_str(), address.port)).await.unwrap()
}

/// Do what the driver does: ask for the busid it was told and check the reply.
async fn drive(address: &RemoteDevice) -> TcpStream {
    let mut driver = connect(address).await;
    driver.write_all(&encode_import_request(&address.busid).unwrap()).await.unwrap();
    let mut reply = vec![0u8; 8 + UsbIpDeviceEntry::SIZE];
    driver.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[..8], [0x01, 0x11, 0x00, 0x03, 0, 0, 0, 0]);
    assert_eq!(&reply[8 + 256..8 + 256 + 31], address.busid.as_bytes());
    assert_eq!(reply[8 + 288..8 + 296], [0, 0, 0, 1, 0, 0, 0, 4]);
    driver
}

#[tokio::test]
async fn relays_both_ways_and_ends_with_the_driver() {
    let (address, (mut from_client, mut to_client), relay) = start().await;
    assert_eq!(address.host, "127.0.0.1");
    let mut driver = drive(&address).await;

    let data: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    let mut received = vec![0u8; data.len()];
    driver.write_all(&data).await.unwrap();
    from_client.read_exact(&mut received).await.unwrap();
    assert_eq!(received, data);

    received.fill(0);
    let (sent, read) = tokio::join!(to_client.write_all(&data), driver.read_exact(&mut received));
    sent.unwrap();
    read.unwrap();
    assert_eq!(received, data);

    // The port is closed after the driver got through.
    assert!(TcpStream::connect(("127.0.0.1", address.port)).await.is_err());

    drop(driver);
    relay.await.unwrap().unwrap();
    assert_eq!(from_client.read(&mut received).await.unwrap(), 0);
}

#[tokio::test]
async fn ends_with_the_server() {
    let (address, server, relay) = start().await;
    let mut driver = drive(&address).await;
    drop(server);
    let _ = relay.await.unwrap();
    assert_eq!(driver.read(&mut [0u8; 1]).await.unwrap(), 0);
}

#[tokio::test]
async fn other_processes_get_nothing_and_do_not_block_the_driver() {
    let (address, (mut from_client, _to_client), _relay) = start().await;
    // One that stays silent, one that hangs up, and one that asks for the
    // device by its real name.
    let _silent = connect(&address).await;
    drop(connect(&address).await);
    let mut guessing = connect(&address).await;
    guessing.write_all(&encode_import_request("1-1").unwrap()).await.unwrap();
    assert_eq!(guessing.read(&mut [0u8; 1]).await.unwrap_or(0), 0);

    let mut driver = drive(&address).await;
    driver.write_all(b"urb").await.unwrap();
    let mut received = [0u8; 3];
    from_client.read_exact(&mut received).await.unwrap();
    assert_eq!(&received, b"urb");
}

#[test]
fn the_busid_is_not_reused() {
    let (a, b) = (secret_busid(), secret_busid());
    assert_eq!(a.len(), 31);
    assert!(a.bytes().all(|c| c.is_ascii_alphanumeric()));
    assert_ne!(a, b);
}
