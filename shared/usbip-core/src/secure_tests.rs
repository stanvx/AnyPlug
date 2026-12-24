use super::*;
use crate::keyring::{Role, DEFAULT_CODE_LIFETIME, MAX_PAIRING_FAILURES};
use tokio::io::{duplex, split, DuplexStream};

fn identity() -> Identity {
    Identity::generate().unwrap()
}

fn keyring() -> (tempfile::TempDir, Keyring) {
    let dir = tempfile::tempdir().unwrap();
    let keyring = Keyring::open(Some(dir.path())).unwrap();
    (dir, keyring)
}

async fn expect_header(stream: &mut DuplexStream, code: u16) {
    let mut header = [0u8; OpCommon::SIZE];
    stream.read_exact(&mut header).await.unwrap();
    assert_eq!(header, OpCommon::new(code).as_bytes());
}

type Served = UsbIpResult<(TunnelKeys, PublicKey, Mode)>;

/// Run a handshake. The client expects the key of `expected`.
async fn session(
    client: &Identity,
    server: &Identity,
    expected: PublicKey,
    mode: Mode,
    verdict: Verdict,
) -> (UsbIpResult<TunnelKeys>, Served) {
    let (mut c, mut s) = duplex(4096);
    let check = |key: &PublicKey| match *key == expected {
        true => Ok(()),
        false => Err(ErrorKind::NotPaired("another server".into()).into()),
    };
    let client = async move { client_session(&mut c, client, mode, check).await };
    let server = async {
        expect_header(&mut s, OP_REQ_SESSION).await;
        server_session(&mut s, server, |_, _| Ok(verdict)).await
    };
    tokio::join!(client, server)
}

async fn tunnel() -> (TunnelKeys, TunnelKeys) {
    let (client, server) = (identity(), identity());
    let (c, s) =
        session(&client, &server, server.public(), Mode::Encrypted, Verdict::Accepted).await;
    let (s, key, mode) = s.unwrap();
    assert_eq!((key, mode), (client.public(), Mode::Encrypted));
    (c.unwrap(), s)
}

#[tokio::test]
async fn an_unknown_server_does_not_learn_who_the_client_is() {
    let (client, server) = (identity(), identity());
    let (c, s) =
        session(&client, &server, identity().public(), Mode::Encrypted, Verdict::Accepted).await;
    assert!(matches!(c.err().unwrap().kind(), ErrorKind::NotPaired(_)));
    // The third message, which would hold the key, never came.
    assert!(matches!(s.err().unwrap().kind(), ErrorKind::Io(_)));
}

#[tokio::test]
async fn refusals_are_reported_to_the_client() {
    let (client, server) = (identity(), identity());
    let run = |mode, verdict| session(&client, &server, server.public(), mode, verdict);
    let (c, s) = run(Mode::Encrypted, Verdict::NotPaired).await;
    assert!(matches!(c.err().unwrap().kind(), ErrorKind::NotPaired(_)));
    assert!(s.is_err());
    let (c, s) = run(Mode::Plain, Verdict::PlainNotAllowed).await;
    assert!(
        matches!(c.err().unwrap().kind(), ErrorKind::NotSupported(m) if m.contains("--allow-plaintext"))
    );
    assert!(s.is_err());
}

/// Whoever is in the middle may change any byte of the handshake. That must
/// not lead to a session, in particular not to one in another mode.
#[tokio::test]
async fn a_changed_handshake_fails() {
    let (client, server) = (identity(), identity());
    // Lengths of the frames that follow the headers: 32, 96 and 65 bytes.
    for (from_client, position) in
        [(true, 12), (true, 44), (true, 60), (true, 108), (false, 14), (false, 60), (false, 100)]
    {
        let (mut c, mut middle_c) = duplex(4096);
        let (mut middle_s, mut s) = duplex(4096);
        let relay = async {
            let (mut from_c, mut to_c) = split(&mut middle_c);
            let (mut from_s, mut to_s) = split(&mut middle_s);
            let up = pump(&mut from_c, &mut to_s, from_client.then_some(position));
            let down = pump(&mut from_s, &mut to_c, (!from_client).then_some(position));
            tokio::join!(up, down);
        };
        let ends = async {
            let client = async {
                client_session(&mut c, &client, Mode::Encrypted, |_| Ok(())).await.is_ok()
            };
            let server = async {
                expect_header(&mut s, OP_REQ_SESSION).await;
                server_session(&mut s, &server, |_, _| Ok(Verdict::Accepted)).await.is_ok()
            };
            // One side notices; the other one only sees the end of the stream.
            tokio::select! { ok = client => ok, ok = server => ok }
        };
        let ok = tokio::select! { ok = ends => ok, _ = relay => false };
        assert!(!ok, "from_client={from_client} position={position}");
    }
}

async fn pump(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    target: Option<usize>,
) {
    let (mut buf, mut seen) = ([0u8; 512], 0);
    while let Ok(n @ 1..) = from.read(&mut buf).await {
        if let Some(t) = target.filter(|t| (seen..seen + n).contains(t)) {
            buf[t - seen] ^= 1;
        }
        seen += n;
        if to.write_all(&buf[..n]).await.is_err() {
            break;
        }
    }
}

// ─── Pairing ─────────────────────────────────────────────────────

async fn pair(
    client: &Identity,
    ring: &Keyring,
    code: &PairingCode,
) -> (UsbIpResult<(PublicKey, String)>, Result<Peer, PairingRefusal>) {
    let (mut c, mut s) = duplex(4096);
    let client = async move { client_pair(&mut c, client, code, "couch\n").await };
    let server = async move {
        expect_header(&mut s, OP_REQ_PAIR).await;
        server_pair(&mut s, ring, "attic").await.unwrap()
    };
    tokio::join!(client, server)
}

#[tokio::test]
async fn pairing_exchanges_keys_and_names_once() {
    let (_dir, ring) = keyring();
    let client = identity();
    let code = ring.open_pairing(DEFAULT_CODE_LIFETIME).unwrap();
    let (c, s) = pair(&client, &ring, &code).await;
    assert_eq!(c.unwrap(), (ring.identity().public(), "attic".into()));
    let peer = s.unwrap();
    assert_eq!((peer.key, peer.name.as_str()), (client.public(), "couch"));
    assert_eq!(ring.peers(Role::Client).unwrap(), [peer]);

    // The same code again, from somebody who overheard it.
    let (c, s) = pair(&identity(), &ring, &code).await;
    assert!(matches!(c.unwrap_err().kind(), ErrorKind::NotPaired(m) if m.contains("new code")));
    assert_eq!(s, Err(PairingRefusal::NotOpen));
    assert_eq!(ring.peers(Role::Client).unwrap().len(), 1);
}

#[tokio::test]
async fn wrong_codes_are_refused_and_limited() {
    let (_dir, ring) = keyring();
    let code = ring.open_pairing(DEFAULT_CODE_LIFETIME).unwrap();
    let wrong = PairingCode::generate().unwrap();
    for _ in 0..MAX_PAIRING_FAILURES {
        let (c, s) = pair(&identity(), &ring, &wrong).await;
        assert!(matches!(c.unwrap_err().kind(), ErrorKind::NotPaired(m) if m.contains("wrong")));
        assert!(matches!(s, Err(PairingRefusal::WrongCode { .. })));
    }
    // Now not even the right one works.
    assert_eq!(pair(&identity(), &ring, &code).await.1, Err(PairingRefusal::NotOpen));
    assert!(ring.peers(Role::Client).unwrap().is_empty());
}

#[tokio::test]
async fn an_expired_code_is_refused() {
    let (_dir, ring) = keyring();
    let code = ring.open_pairing(std::time::Duration::from_secs(1)).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(pair(&identity(), &ring, &code).await.1, Err(PairingRefusal::NotOpen));
}

/// Somebody between the two computers, who does not know the code, cannot make
/// the client accept their key, even by claiming success.
#[tokio::test]
async fn a_server_without_the_code_is_not_accepted() {
    let (_dir, ring) = keyring();
    let code = PairingCode::generate().unwrap();
    ring.open_pairing(DEFAULT_CODE_LIFETIME).unwrap();
    let (mut c, mut s) = duplex(4096);
    let me = identity();
    let client = client_pair(&mut c, &me, &code, "couch");
    let impostor = async {
        expect_header(&mut s, OP_REQ_PAIR).await;
        let prologue = prologue(OP_REQ_PAIR);
        let mut noise = builder(PAIRING_PATTERN, &prologue, ring.identity())
            .unwrap()
            .psk(3, &[7; 32])
            .unwrap()
            .build_responder()
            .unwrap();
        start_server(&mut s, &mut noise, OP_REP_PAIR).await.unwrap();
        let message = read_frame(&mut s).await.unwrap();
        assert!(noise.read_message(&message, &mut [0; 512]).is_err());
        let mut forged = OpCommon::new(OP_REP_PAIR).as_bytes().to_vec();
        forged.extend_from_slice(&[0, 20]);
        forged.extend_from_slice(&[1; 20]);
        s.write_all(&forged).await.unwrap();
    };
    let (result, ()) = tokio::join!(client, impostor);
    assert!(matches!(result.unwrap_err().kind(), ErrorKind::Encryption(_)));
}

#[tokio::test]
async fn old_and_foreign_servers_are_recognized() {
    for reply in [vec![], OpCommon::with_status(0x0F01, 1).as_bytes().to_vec()] {
        let (mut c, mut s) = duplex(4096);
        let me = identity();
        let client = client_session(&mut c, &me, Mode::Encrypted, |_| Ok(()));
        let server = async move { s.write_all(&reply).await.unwrap() };
        let (result, ()) = tokio::join!(client, server);
        assert!(matches!(result.err().unwrap().kind(), ErrorKind::NotSupported(_)));
    }
}

// ─── Records ─────────────────────────────────────────────────────

#[tokio::test]
async fn round_trip_both_directions_across_record_sizes() {
    let (client, server) = tunnel().await;
    let (a, b) = duplex(1000);
    let (ar, aw) = split(a);
    let (br, bw) = split(b);
    let (mut client_r, mut client_w) = client.wrap(ar, aw);
    let (mut server_r, mut server_w) = server.wrap(br, bw);

    // Longer than one record, and longer than the pipe, so both the
    // record split and partial reads are exercised.
    let big: Vec<u8> = (0..150_000u32).map(|i| i as u8).collect();
    let expected = big.clone();
    let send = async {
        client_w.write_all(b"x").await.unwrap();
        client_w.write_all(&big).await.unwrap();
    };
    let recv = async {
        let mut got = vec![0u8; 1 + expected.len()];
        server_r.read_exact(&mut got).await.unwrap();
        assert_eq!(got[0], b'x');
        assert_eq!(&got[1..], &expected[..]);
    };
    tokio::join!(send, recv);

    server_w.write_all(b"reply").await.unwrap();
    let mut got = [0u8; 5];
    client_r.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"reply");
}

#[tokio::test]
async fn directions_use_different_keys_and_nonces_advance() {
    let (mut client, mut server) = tunnel().await;
    let mut first = Vec::new();
    let mut second = Vec::new();
    let mut other_direction = Vec::new();
    client.send.seal(b"same", &mut first).unwrap();
    client.send.seal(b"same", &mut second).unwrap();
    server.send.seal(b"same", &mut other_direction).unwrap();
    assert_ne!(first, second);
    assert_ne!(first, other_direction);
}

async fn read_records(keys: TunnelKeys, wire: Vec<u8>) -> io::Result<Vec<u8>> {
    let (mut reader, _) = keys.wrap(io::Cursor::new(wire), tokio::io::sink());
    let mut out = Vec::new();
    reader.read_to_end(&mut out).await?;
    Ok(out)
}

#[tokio::test]
async fn replayed_record_is_rejected() {
    let (mut client, server) = tunnel().await;
    let mut wire = Vec::new();
    client.send.seal(b"once", &mut wire).unwrap();
    let replay = [wire.clone(), wire].concat();
    assert_eq!(read_records(server, replay).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
}

#[tokio::test]
async fn reflected_record_is_rejected() {
    let (mut client, _server) = tunnel().await;
    let mut wire = Vec::new();
    client.send.seal(b"mirror", &mut wire).unwrap();
    assert!(read_records(client, wire).await.is_err());
}

#[tokio::test]
async fn tampered_and_truncated_records_are_rejected() {
    let (mut client, server) = tunnel().await;
    let mut wire = Vec::new();
    client.send.seal(b"payload", &mut wire).unwrap();
    *wire.last_mut().unwrap() ^= 1;
    assert!(read_records(server, wire).await.is_err());

    let (mut client, server) = tunnel().await;
    let mut wire = Vec::new();
    client.send.seal(b"payload", &mut wire).unwrap();
    wire.pop();
    assert_eq!(read_records(server, wire).await.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}

#[tokio::test]
async fn record_without_content_is_rejected() {
    let (_client, server) = tunnel().await;
    let wire = [0, 16].to_vec();
    assert_eq!(read_records(server, wire).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
}

/// What encryption itself costs, without the way through another process. Run
/// with `cargo test --release -p usbip-core cost_of -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "a measurement"]
async fn cost_of_a_record() {
    const COUNT: u32 = 200_000;
    let (mut client, mut server) = tunnel().await;
    for size in [56, 16 * 1024] {
        let (data, mut wire, mut plain) = (vec![7u8; size], Vec::new(), vec![0u8; size + TAG_SIZE]);
        let start = std::time::Instant::now();
        for _ in 0..COUNT {
            wire.clear();
            client.send.seal(&data, &mut wire).unwrap();
            server.receive.open_into(&wire[LENGTH_SIZE..], &mut plain).unwrap();
        }
        println!("{size} bytes, sealed and opened: {:?}", start.elapsed() / COUNT);
    }
}
