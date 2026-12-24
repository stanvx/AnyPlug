//! Encrypted tunnel for USB/IP connections (AnyPlug extension).
//!
//! The client opens the tunnel as the first thing on a new connection, before
//! any `OP_*` request, so device lists, busids and all URB traffic are covered:
//!
//! ```text
//! client -> server   op_common(OP_REQ_SECURE)          X25519 public key (32)
//! server -> client   op_common(OP_REP_SECURE, status)  X25519 public key (32, status 0 only)
//! both directions    records: [u32 length][ciphertext][16-byte tag]
//! ```
//!
//! ## Keys and nonces
//!
//! Each direction has its own AES-256-GCM key, derived with HKDF-SHA256 from
//! the ephemeral X25519 secret and both public keys. The nonce is a 64-bit
//! record counter that is never transmitted. One key is therefore only ever
//! used by one sender with a strictly increasing nonce, and a replayed,
//! reordered, dropped or reflected record fails authentication. The record
//! length is authenticated as associated data.
//!
//! ## What this does not protect against
//!
//! **The key exchange is not authenticated.** Neither side proves who it is,
//! so an attacker who can intercept and modify traffic can run one exchange
//! with each side and read everything. The tunnel protects against passive
//! eavesdropping only until device pairing is added.

use std::io;
use std::pin::Pin;
use std::task::{ready, Context, Poll};

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::hkdf::{Salt, HKDF_SHA256};
use ring::rand::SystemRandom;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use zerocopy::{FromBytes, IntoBytes};

use crate::error::{ErrorKind, UsbIpError, UsbIpResult};
use crate::protocol::{OpCommon, OP_REP_SECURE, OP_REQ_SECURE, STATUS_SUCCESS};

/// Size of an X25519 public key.
pub const PUBLIC_KEY_SIZE: usize = 32;

/// Largest plaintext carried by one record.
pub const MAX_RECORD_PLAINTEXT: usize = 64 * 1024;

const TAG_SIZE: usize = 16;
const LENGTH_SIZE: usize = 4;
const HKDF_SALT: &[u8] = b"anyplug usbip tunnel v2";
const LABEL_CLIENT_TO_SERVER: &[u8] = b"client to server";
const LABEL_SERVER_TO_CLIENT: &[u8] = b"server to client";

fn encryption_error(message: &str) -> UsbIpError {
    UsbIpError::from(ErrorKind::Encryption(message.into()))
}

// ─── Handshake ───────────────────────────────────────────────────

/// Keys for the two directions, seen from one end of the tunnel.
pub struct TunnelKeys {
    send: DirectionKey,
    receive: DirectionKey,
}

impl TunnelKeys {
    /// Wrap the two halves of the connection.
    pub fn wrap<R, W>(self, reader: R, writer: W) -> (SecureReader<R>, SecureWriter<W>) {
        (SecureReader::new(reader, self.receive), SecureWriter::new(writer, self.send))
    }
}

/// Run the client side of the handshake on a fresh connection.
pub async fn client_handshake<S>(stream: &mut S) -> UsbIpResult<TunnelKeys>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (private, public) = generate_key()?;
    let mut hello = Vec::with_capacity(OpCommon::SIZE + PUBLIC_KEY_SIZE);
    hello.extend_from_slice(OpCommon::new(OP_REQ_SECURE).as_bytes());
    hello.extend_from_slice(&public);
    stream.write_all(&hello).await?;
    stream.flush().await?;

    let mut header = [0u8; OpCommon::SIZE];
    stream.read_exact(&mut header).await.map_err(|_| {
        encryption_error("server closed the connection; it may not support encryption")
    })?;
    let header = OpCommon::read_from_bytes(&header).expect("buffer has the exact size");
    if header.code.get() != OP_REP_SECURE || header.status.get() != STATUS_SUCCESS {
        return Err(encryption_error("server refused to open an encrypted tunnel"));
    }
    let mut server_public = [0u8; PUBLIC_KEY_SIZE];
    stream.read_exact(&mut server_public).await?;

    let [client_to_server, server_to_client] =
        derive_keys(private, &server_public, &public, &server_public)?;
    Ok(TunnelKeys { send: client_to_server, receive: server_to_client })
}

/// Run the server side of the handshake, after the `OP_REQ_SECURE` header has
/// been read from `stream`.
pub async fn server_handshake<S>(stream: &mut S) -> UsbIpResult<TunnelKeys>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut client_public = [0u8; PUBLIC_KEY_SIZE];
    stream.read_exact(&mut client_public).await?;

    let (private, public) = generate_key()?;
    let [client_to_server, server_to_client] =
        derive_keys(private, &client_public, &client_public, &public)?;

    let mut hello = Vec::with_capacity(OpCommon::SIZE + PUBLIC_KEY_SIZE);
    hello.extend_from_slice(OpCommon::new(OP_REP_SECURE).as_bytes());
    hello.extend_from_slice(&public);
    stream.write_all(&hello).await?;
    stream.flush().await?;

    Ok(TunnelKeys { send: server_to_client, receive: client_to_server })
}

fn generate_key() -> UsbIpResult<(EphemeralPrivateKey, [u8; PUBLIC_KEY_SIZE])> {
    let private = EphemeralPrivateKey::generate(&X25519, &SystemRandom::new())
        .map_err(|_| encryption_error("key generation failed"))?;
    let public = private
        .compute_public_key()
        .ok()
        .and_then(|key| key.as_ref().try_into().ok())
        .ok_or_else(|| encryption_error("key generation failed"))?;
    Ok((private, public))
}

/// Derive `[client_to_server, server_to_client]`.
///
/// `agree_ephemeral` rejects the all-zero shared secret that low-order public
/// keys would produce.
fn derive_keys(
    private: EphemeralPrivateKey,
    peer_public: &[u8; PUBLIC_KEY_SIZE],
    client_public: &[u8; PUBLIC_KEY_SIZE],
    server_public: &[u8; PUBLIC_KEY_SIZE],
) -> UsbIpResult<[DirectionKey; 2]> {
    let peer = UnparsedPublicKey::new(&X25519, peer_public);
    agree_ephemeral(private, &peer, |secret| {
        let prk = Salt::new(HKDF_SHA256, HKDF_SALT).extract(secret);
        let expand = |label: &[u8]| -> Result<DirectionKey, ring::error::Unspecified> {
            let info = [label, client_public.as_slice(), server_public.as_slice()];
            let key = UnboundKey::from(prk.expand(&info, &AES_256_GCM)?);
            Ok(DirectionKey { key: LessSafeKey::new(key), counter: 0 })
        };
        Ok::<_, ring::error::Unspecified>([
            expand(LABEL_CLIENT_TO_SERVER)?,
            expand(LABEL_SERVER_TO_CLIENT)?,
        ])
    })
    .and_then(|keys| keys)
    .map_err(|_| encryption_error("key agreement failed"))
}

// ─── Record protection ───────────────────────────────────────────

/// Key and record counter for one direction of one connection.
struct DirectionKey {
    key: LessSafeKey,
    counter: u64,
}

impl DirectionKey {
    fn next_nonce(&mut self) -> UsbIpResult<Nonce> {
        let mut nonce = [0u8; NONCE_LEN];
        nonce[NONCE_LEN - 8..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter =
            self.counter.checked_add(1).ok_or_else(|| encryption_error("nonces exhausted"))?;
        Ok(Nonce::assume_unique_for_key(nonce))
    }

    /// Append one sealed record to `out`.
    fn seal(&mut self, plaintext: &[u8], out: &mut Vec<u8>) -> UsbIpResult<()> {
        debug_assert!(!plaintext.is_empty() && plaintext.len() <= MAX_RECORD_PLAINTEXT);
        let length = ((plaintext.len() + TAG_SIZE) as u32).to_be_bytes();
        out.extend_from_slice(&length);
        let body = out.len();
        out.extend_from_slice(plaintext);
        let nonce = self.next_nonce()?;
        let tag = self
            .key
            .seal_in_place_separate_tag(nonce, Aad::from(length), &mut out[body..])
            .map_err(|_| encryption_error("encryption failed"))?;
        out.extend_from_slice(tag.as_ref());
        Ok(())
    }

    /// Decrypt a record body in place and return the plaintext length.
    fn open(&mut self, length: [u8; LENGTH_SIZE], body: &mut [u8]) -> UsbIpResult<usize> {
        let nonce = self.next_nonce()?;
        self.key
            .open_in_place(nonce, Aad::from(length), body)
            .map(|plaintext| plaintext.len())
            .map_err(|_| encryption_error("record failed authentication"))
    }
}

/// Decrypting reader. Presents the tunnel as a plain byte stream.
pub struct SecureReader<R> {
    inner: R,
    key: DirectionKey,
    length: [u8; LENGTH_SIZE],
    length_filled: usize,
    /// Record body; ciphertext while filling, plaintext in `ready` afterwards.
    body: Vec<u8>,
    body_filled: usize,
    ready: std::ops::Range<usize>,
}

impl<R> SecureReader<R> {
    fn new(inner: R, key: DirectionKey) -> Self {
        Self {
            inner,
            key,
            length: [0; LENGTH_SIZE],
            length_filled: 0,
            body: Vec::new(),
            body_filled: 0,
            ready: 0..0,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for SecureReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if !this.ready.is_empty() {
                let n = this.ready.len().min(out.remaining());
                out.put_slice(&this.body[this.ready.start..this.ready.start + n]);
                this.ready.start += n;
                return Poll::Ready(Ok(()));
            }

            if this.length_filled < LENGTH_SIZE {
                let mut buf = ReadBuf::new(&mut this.length[this.length_filled..]);
                ready!(Pin::new(&mut this.inner).poll_read(cx, &mut buf))?;
                let n = buf.filled().len();
                if n == 0 {
                    // End of stream is only clean between records.
                    return Poll::Ready(if this.length_filled == 0 {
                        Ok(())
                    } else {
                        Err(io::ErrorKind::UnexpectedEof.into())
                    });
                }
                this.length_filled += n;
                if this.length_filled < LENGTH_SIZE {
                    continue;
                }
                let len = u32::from_be_bytes(this.length) as usize;
                if len <= TAG_SIZE || len > MAX_RECORD_PLAINTEXT + TAG_SIZE {
                    return Poll::Ready(Err(invalid_data("invalid encrypted record length")));
                }
                this.body.resize(len, 0);
                this.body_filled = 0;
            }

            let mut buf = ReadBuf::new(&mut this.body[this.body_filled..]);
            ready!(Pin::new(&mut this.inner).poll_read(cx, &mut buf))?;
            let n = buf.filled().len();
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
            }
            this.body_filled += n;
            if this.body_filled == this.body.len() {
                let len = this
                    .key
                    .open(this.length, &mut this.body)
                    .map_err(|_| invalid_data("encrypted record failed authentication"))?;
                this.ready = 0..len;
                this.length_filled = 0;
            }
        }
    }
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Encrypting writer.
pub struct SecureWriter<W> {
    inner: W,
    key: DirectionKey,
    buf: Vec<u8>,
}

impl<W> SecureWriter<W> {
    fn new(inner: W, key: DirectionKey) -> Self {
        Self { inner, key, buf: Vec::new() }
    }
}

impl<W: AsyncWrite + Unpin> SecureWriter<W> {
    /// Encrypt and send `data`.
    ///
    /// Not cancellation safe: dropping the future part way leaves a truncated
    /// record on the wire, after which the connection is unusable.
    pub async fn write_all(&mut self, data: &[u8]) -> UsbIpResult<()> {
        for chunk in data.chunks(MAX_RECORD_PLAINTEXT) {
            self.buf.clear();
            self.key.seal(chunk, &mut self.buf)?;
            self.inner.write_all(&self.buf).await?;
        }
        self.inner.flush().await?;
        Ok(())
    }
}

// ─── Plain or encrypted halves ───────────────────────────────────

/// Read half of a connection that may or may not be encrypted.
pub enum WireReader<R> {
    Plain(R),
    Secure(Box<SecureReader<R>>),
}

impl<R: AsyncRead + Unpin> AsyncRead for WireReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_read(cx, out),
            Self::Secure(inner) => Pin::new(inner).poll_read(cx, out),
        }
    }
}

/// Write half of a connection that may or may not be encrypted.
pub enum WireWriter<W> {
    Plain(W),
    Secure(Box<SecureWriter<W>>),
}

impl<W> WireWriter<W> {
    pub fn is_encrypted(&self) -> bool {
        matches!(self, Self::Secure(_))
    }

    /// The socket or other writer underneath.
    pub fn get_ref(&self) -> &W {
        match self {
            Self::Plain(inner) => inner,
            Self::Secure(writer) => &writer.inner,
        }
    }

    /// Take the writer apart, for callers that write to the socket themselves.
    pub fn into_parts(self) -> (WireEncoder, W) {
        match self {
            Self::Plain(inner) => (WireEncoder(None), inner),
            Self::Secure(writer) => (WireEncoder(Some(writer.key)), writer.inner),
        }
    }
}

impl<W: AsyncWrite + Unpin> WireWriter<W> {
    pub async fn write_all(&mut self, data: &[u8]) -> UsbIpResult<()> {
        match self {
            Self::Plain(inner) => {
                inner.write_all(data).await?;
                inner.flush().await?;
                Ok(())
            },
            Self::Secure(inner) => inner.write_all(data).await,
        }
    }
}

/// Turns outgoing messages into the bytes that go on the wire.
///
/// Everything it returns has to be sent, in the order it was produced.
pub struct WireEncoder(Option<DirectionKey>);

impl WireEncoder {
    /// Append the wire form of `data` to `out`.
    pub fn encode(&mut self, data: &[u8], out: &mut Vec<u8>) -> UsbIpResult<()> {
        match &mut self.0 {
            None => out.extend_from_slice(data),
            Some(key) => {
                for chunk in data.chunks(MAX_RECORD_PLAINTEXT) {
                    key.seal(chunk, out)?;
                }
            },
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, split};

    async fn tunnel() -> (TunnelKeys, TunnelKeys) {
        let (mut c, mut s) = duplex(4096);
        let server = async {
            let mut header = [0u8; OpCommon::SIZE];
            s.read_exact(&mut header).await.unwrap();
            assert_eq!(header, [0x01, 0x11, 0x8F, 0x01, 0, 0, 0, 0]);
            server_handshake(&mut s).await.unwrap()
        };
        let (client, server) = tokio::join!(client_handshake(&mut c), server);
        (client.unwrap(), server)
    }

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
        assert_eq!(
            read_records(server, replay).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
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
        assert_eq!(
            read_records(server, wire).await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[tokio::test]
    async fn oversize_record_length_is_rejected_before_allocation() {
        let (_client, server) = tunnel().await;
        let wire = u32::MAX.to_be_bytes().to_vec();
        assert_eq!(
            read_records(server, wire).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
