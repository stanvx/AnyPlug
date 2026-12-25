//! Authenticated sessions between paired computers, and pairing itself
//! (AnyPlug extension).
//!
//! Both are [Noise](https://noiseprotocol.org) handshakes, carried out by the
//! `snow` crate. PROTOCOL.md section 5 has the exact format.
//!
//! - A **session** is `Noise_XX_25519_AESGCM_SHA256`. Each side proves that it
//!   has the private half of its permanent key, and each checks that it knows
//!   the public half of the other one. The client does so first, so it does not
//!   tell an unknown server who it is.
//! - **Pairing** is `Noise_XXpsk3_25519_AESGCM_SHA256`, whose pre-shared key
//!   comes from the pairing code. If it succeeds, both know that the permanent
//!   key they received belongs to the computer that has the code.
//!
//! After a session handshake everything is encrypted in records:
//! `[u16 length][ciphertext][16-byte tag]`. Each direction has its own
//! AES-256-GCM key, and the nonce is the number of the record, which is never
//! sent. A replayed, reordered, dropped or reflected record therefore fails.
//!
//! A client may ask for [`Mode::Plain`], in which only the operation phase is
//! protected and the URBs are not. See there for what that means.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};

use snow::{Builder, HandshakeState, StatelessTransportState};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use zerocopy::{FromBytes, IntoBytes};

use crate::error::{ErrorCategory, ErrorKind, UsbIpError, UsbIpResult};
use crate::keyring::{clean_name, Identity, Keyring, PairingRefusal, Peer, PublicKey, KEY_SIZE};
use crate::pairing_code::{PairingCode, PSK_SIZE};
use crate::protocol::{
    OpCommon, OP_REP_PAIR, OP_REP_SESSION, OP_REQ_PAIR, OP_REQ_SESSION, STATUS_ST_ERROR,
    STATUS_ST_NA, STATUS_SUCCESS,
};

const SESSION_PATTERN: &str = "Noise_XX_25519_AESGCM_SHA256";
const PAIRING_PATTERN: &str = "Noise_XXpsk3_25519_AESGCM_SHA256";
/// Position of the pre-shared key in [`PAIRING_PATTERN`].
const PSK_POSITION: usize = 3;
/// Followed by the request header, this is the prologue of both handshakes.
const PROLOGUE: &[u8] = b"AnyPlug USB/IP 1";

const TAG_SIZE: usize = 16;
const LENGTH_SIZE: usize = 2;
/// Largest plaintext carried by one record.
pub const MAX_RECORD_PLAINTEXT: usize = u16::MAX as usize - TAG_SIZE;
/// Handshake messages are smaller, even with a long name in them.
const MAX_HANDSHAKE_MESSAGE: usize = 1024;

fn encryption_error(message: &str) -> UsbIpError {
    UsbIpError::from(ErrorKind::Encryption(message.into()))
}

fn noise_error(_: snow::Error) -> UsbIpError {
    encryption_error("handshake failed")
}

// ─── Handshakes ──────────────────────────────────────────────────

/// What is encrypted in a session. Chosen by the client as part of the
/// handshake, so nobody on the way can change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Encrypted,
    /// Only the device list and the import request. The URBs follow in the
    /// clear, which lets the kernel use the socket directly.
    ///
    /// Both computers still know that they opened the connection with each
    /// other. But whoever can see the packets can read what is typed, and
    /// whoever can change them can take over the connection. For networks that
    /// protect the traffic themselves, such as Tailscale.
    Plain,
}

/// The server's decision about a client that has proven who it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Accepted,
    NotPaired,
    PlainNotAllowed,
}

/// Keys for the two directions, seen from one end of the tunnel.
pub struct TunnelKeys {
    send: SealKey,
    receive: OpenKey,
}

impl TunnelKeys {
    fn new(handshake: HandshakeState) -> UsbIpResult<Self> {
        let state = handshake.into_stateless_transport_mode().map_err(noise_error)?;
        let state = Arc::new(state);
        Ok(Self {
            send: SealKey { state: state.clone(), counter: 0 },
            receive: OpenKey { state, counter: 0 },
        })
    }

    /// Wrap the two halves of the connection.
    pub fn wrap<R, W>(self, reader: R, writer: W) -> (SecureReader<R>, SecureWriter<W>) {
        (SecureReader::new(reader, self.receive), SecureWriter::new(writer, self.send))
    }
}

pub(crate) fn generate_keypair() -> UsbIpResult<([u8; KEY_SIZE], PublicKey)> {
    let pattern = SESSION_PATTERN.parse().map_err(noise_error)?;
    let pair = Builder::new(pattern).generate_keypair().map_err(noise_error)?;
    let private = pair.private.try_into().map_err(|_| encryption_error("bad key size"))?;
    Ok((private, PublicKey::try_from(pair.public.as_slice())?))
}

fn builder<'a>(
    pattern: &str,
    prologue: &'a [u8],
    identity: &'a Identity,
) -> UsbIpResult<Builder<'a>> {
    Builder::new(pattern.parse().map_err(noise_error)?)
        .prologue(prologue)
        .and_then(|b| b.local_private_key(identity.private()))
        .map_err(noise_error)
}

fn prologue(request: u16) -> Vec<u8> {
    [PROLOGUE, OpCommon::new(request).as_bytes()].concat()
}

fn remote_key(handshake: &HandshakeState) -> UsbIpResult<PublicKey> {
    let key = handshake.get_remote_static().ok_or_else(|| encryption_error("no key received"))?;
    PublicKey::try_from(key)
}

/// Open a session with a server, to which the connection has just been made.
///
/// `check` gets the server's key and decides whether it is the right one.
/// Nothing that identifies this client has been sent by then.
///
/// An error of kind [`ErrorKind::NotSupported`] means that the server does not
/// know this request.
pub async fn client_session<S>(
    stream: &mut S,
    identity: &Identity,
    mode: Mode,
    check: impl FnOnce(&PublicKey) -> UsbIpResult<()>,
) -> UsbIpResult<TunnelKeys>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let prologue = prologue(OP_REQ_SESSION);
    let mut noise =
        builder(SESSION_PATTERN, &prologue, identity)?.build_initiator().map_err(noise_error)?;
    start_client(stream, &mut noise, OP_REQ_SESSION, OP_REP_SESSION).await?;
    check(&remote_key(&noise)?)?;
    let mode = [match mode {
        Mode::Encrypted => 0,
        Mode::Plain => 1,
    }];
    write_frame(stream, &[], &handshake_message(&mut noise, &mode)?).await?;

    let mut keys = TunnelKeys::new(noise)?;
    let verdict = keys.receive.open(&read_frame(stream).await?)?;
    match verdict.first() {
        Some(0) => Ok(keys),
        Some(2) => Err(ErrorKind::NotSupported(
            "the server does not allow unencrypted sessions (usbip-server --allow-plaintext)"
                .into(),
        )
        .into()),
        _ => Err(ErrorKind::NotPaired("the server does not know this computer".into()).into()),
    }
}

/// Serve a session, after the [`OP_REQ_SESSION`] header has been read.
///
/// `decide` is asked about the client's key. Unless it accepts, the client is
/// told and an error returned.
pub async fn server_session<S>(
    stream: &mut S,
    identity: &Identity,
    decide: impl FnOnce(&PublicKey, Mode) -> UsbIpResult<Verdict>,
) -> UsbIpResult<(TunnelKeys, PublicKey, Mode)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let prologue = prologue(OP_REQ_SESSION);
    let mut noise =
        builder(SESSION_PATTERN, &prologue, identity)?.build_responder().map_err(noise_error)?;
    start_server(stream, &mut noise, OP_REP_SESSION).await?;
    let mut payload = [0u8; MAX_HANDSHAKE_MESSAGE];
    let message = read_frame(stream).await?;
    let length = noise.read_message(&message, &mut payload).map_err(noise_error)?;
    let mode = match payload[..length].first() {
        Some(0) => Mode::Encrypted,
        Some(1) => Mode::Plain,
        _ => return Err(encryption_error("client asked for an unknown kind of session")),
    };
    let key = remote_key(&noise)?;
    let verdict = decide(&key, mode)?;

    let mut keys = TunnelKeys::new(noise)?;
    let mut record = Vec::new();
    let code = match verdict {
        Verdict::Accepted => 0,
        Verdict::NotPaired => 1,
        Verdict::PlainNotAllowed => 2,
    };
    keys.send.seal(&[code], &mut record)?;
    stream.write_all(&record).await?;
    stream.flush().await?;
    let refusal = match verdict {
        Verdict::Accepted => return Ok((keys, key, mode)),
        Verdict::NotPaired => "it is not paired",
        Verdict::PlainNotAllowed => "it asked for an unencrypted session",
    };
    Err(ErrorKind::NotPaired(format!("refused client {}: {refusal}", key.fingerprint())).into())
}

/// Pair with a server. Returns its key and name, which the caller has to
/// remember.
pub async fn client_pair<S>(
    stream: &mut S,
    identity: &Identity,
    code: &PairingCode,
    own_name: &str,
) -> UsbIpResult<(PublicKey, String)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let psk = code.derive_psk();
    let prologue = prologue(OP_REQ_PAIR);
    let mut noise = builder(PAIRING_PATTERN, &prologue, identity)?
        .psk(PSK_POSITION as u8, &psk)
        .and_then(Builder::build_initiator)
        .map_err(noise_error)?;
    start_client(stream, &mut noise, OP_REQ_PAIR, OP_REP_PAIR).await?;
    let name = clean_name(own_name);
    write_frame(stream, &[], &handshake_message(&mut noise, name.as_bytes())?).await?;

    // Not authenticated, but then it can only make the attempt fail.
    if read_reply(stream, OP_REP_PAIR).await? != STATUS_SUCCESS {
        return Err(ErrorKind::NotPaired(
            "the pairing code is wrong, or the server is not the one that showed it".into(),
        )
        .into());
    }
    // This is what proves that the server knows the code.
    let key = remote_key(&noise)?;
    let name = TunnelKeys::new(noise)?.receive.open(&read_frame(stream).await?)?;
    Ok((key, clean_name(&String::from_utf8_lossy(&name))))
}

/// Serve a pairing attempt, after the [`OP_REQ_PAIR`] header has been read.
pub async fn server_pair<S>(
    stream: &mut S,
    keyring: &Keyring,
    own_name: &str,
) -> UsbIpResult<Result<Peer, PairingRefusal>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let refuse = |status| OpCommon::with_status(OP_REP_PAIR, status);
    if !keyring.is_pairing_open()? {
        stream.write_all(refuse(STATUS_ST_NA).as_bytes()).await?;
        return Ok(Err(PairingRefusal::NotOpen));
    }
    let prologue = prologue(OP_REQ_PAIR);
    let mut noise = builder(PAIRING_PATTERN, &prologue, keyring.identity())?
        .build_responder()
        .map_err(noise_error)?;
    start_server(stream, &mut noise, OP_REP_PAIR).await?;
    let message = read_frame(stream).await?;

    let checked = keyring.check_pairing(|psk: &[u8; PSK_SIZE]| {
        let mut name = [0u8; MAX_HANDSHAKE_MESSAGE];
        noise.set_psk(PSK_POSITION, psk).map_err(noise_error)?;
        let length = noise.read_message(&message, &mut name).map_err(noise_error)?;
        Ok((remote_key(&noise)?, String::from_utf8_lossy(&name[..length]).into_owned()))
    })?;
    let mut reply = Vec::new();
    match &checked {
        Ok(_) => {
            reply.extend_from_slice(OpCommon::new(OP_REP_PAIR).as_bytes());
            TunnelKeys::new(noise)?.send.seal(clean_name(own_name).as_bytes(), &mut reply)?;
        },
        Err(_) => reply.extend_from_slice(refuse(STATUS_ST_ERROR).as_bytes()),
    }
    stream.write_all(&reply).await?;
    stream.flush().await?;
    Ok(checked)
}

/// Send the first message and read the second one.
async fn start_client<S>(
    stream: &mut S,
    noise: &mut HandshakeState,
    request: u16,
    reply: u16,
) -> UsbIpResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let message = handshake_message(noise, &[])?;
    write_frame(stream, OpCommon::new(request).as_bytes(), &message).await?;
    match read_reply(stream, reply).await? {
        STATUS_SUCCESS => {},
        STATUS_ST_NA if request == OP_REQ_PAIR => return Err(ErrorKind::NotPaired(
            "the server is not waiting for a pairing; get a new code with \"usbip-server pair\""
                .into(),
        )
        .into()),
        _ => {
            let message = "the server does not offer paired sessions";
            return Err(ErrorKind::NotSupported(message.into()).into());
        },
    }
    let message = read_frame(stream).await?;
    noise.read_message(&message, &mut [0u8; MAX_HANDSHAKE_MESSAGE]).map_err(noise_error)?;
    Ok(())
}

/// Read the first message and answer it with the second one.
async fn start_server<S>(stream: &mut S, noise: &mut HandshakeState, reply: u16) -> UsbIpResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let message = read_frame(stream).await?;
    noise.read_message(&message, &mut [0u8; MAX_HANDSHAKE_MESSAGE]).map_err(noise_error)?;
    let message = handshake_message(noise, &[])?;
    write_frame(stream, OpCommon::new(reply).as_bytes(), &message).await
}

fn handshake_message(noise: &mut HandshakeState, payload: &[u8]) -> UsbIpResult<Vec<u8>> {
    let mut message = vec![0u8; MAX_HANDSHAKE_MESSAGE];
    let length = noise.write_message(payload, &mut message).map_err(noise_error)?;
    message.truncate(length);
    Ok(message)
}

async fn write_frame<S: AsyncWrite + Unpin>(
    stream: &mut S,
    header: &[u8],
    message: &[u8],
) -> UsbIpResult<()> {
    let length = (message.len() as u16).to_be_bytes();
    stream.write_all(&[header, length.as_slice(), message].concat()).await?;
    Ok(stream.flush().await?)
}

async fn read_frame<S: AsyncRead + Unpin>(stream: &mut S) -> UsbIpResult<Vec<u8>> {
    let mut length = [0u8; LENGTH_SIZE];
    stream.read_exact(&mut length).await?;
    let length = usize::from(u16::from_be_bytes(length));
    if length > MAX_HANDSHAKE_MESSAGE {
        return Err(encryption_error("handshake message too long"));
    }
    let mut message = vec![0u8; length];
    stream.read_exact(&mut message).await?;
    Ok(message)
}

/// Read a reply header and return its status.
async fn read_reply<S: AsyncRead + Unpin>(stream: &mut S, expected: u16) -> UsbIpResult<u32> {
    let unsupported = || {
        // The kernel's usbipd hangs up on requests it does not know.
        let message = "the server does not know this request; it is not AnyPlug, or too old";
        ErrorKind::NotSupported(message.into())
    };
    let mut header = [0u8; OpCommon::SIZE];
    let read = stream.read_exact(&mut header).await;
    // Or the server is just being restarted.
    read.map_err(|_| UsbIpError::new(unsupported(), ErrorCategory::Transient))?;
    let header = OpCommon::read_from_bytes(&header).expect("buffer has the exact size");
    if header.code.get() != expected {
        return Err(unsupported().into());
    }
    Ok(header.status.get())
}

// ─── Record protection ───────────────────────────────────────────

/// Encrypts one direction of one connection.
///
/// `state` serves both directions, and takes the nonce from us. Only one
/// `SealKey` exists for it, and its counter only goes up.
struct SealKey {
    state: Arc<StatelessTransportState>,
    counter: u64,
}

impl SealKey {
    /// Append one sealed record to `out`.
    fn seal(&mut self, plaintext: &[u8], out: &mut Vec<u8>) -> UsbIpResult<()> {
        debug_assert!(!plaintext.is_empty() && plaintext.len() <= MAX_RECORD_PLAINTEXT);
        let length = plaintext.len() + TAG_SIZE;
        out.extend_from_slice(&(length as u16).to_be_bytes());
        let body = out.len();
        out.resize(body + length, 0);
        let nonce = next(&mut self.counter)?;
        self.state.write_message(nonce, plaintext, &mut out[body..]).map_err(noise_error)?;
        Ok(())
    }
}

/// Decrypts the other direction.
struct OpenKey {
    state: Arc<StatelessTransportState>,
    counter: u64,
}

impl OpenKey {
    /// Decrypt a record body into `out`, which is at least as long, and return
    /// the length of the plaintext.
    fn open_into(&mut self, body: &[u8], out: &mut [u8]) -> UsbIpResult<usize> {
        let nonce = next(&mut self.counter)?;
        self.state
            .read_message(nonce, body, out)
            .map_err(|_| encryption_error("record failed authentication"))
    }

    fn open(&mut self, body: &[u8]) -> UsbIpResult<Vec<u8>> {
        let mut plaintext = vec![0u8; body.len()];
        let length = self.open_into(body, &mut plaintext)?;
        plaintext.truncate(length);
        Ok(plaintext)
    }
}

fn next(counter: &mut u64) -> UsbIpResult<u64> {
    let nonce = *counter;
    // Noise reserves the largest one, which `snow` refuses to use.
    *counter = nonce.checked_add(1).ok_or_else(|| encryption_error("nonces exhausted"))?;
    Ok(nonce)
}

/// Decrypting reader. Presents the tunnel as a plain byte stream.
pub struct SecureReader<R> {
    inner: R,
    key: OpenKey,
    length: [u8; LENGTH_SIZE],
    length_filled: usize,
    /// Encrypted record body.
    body: Vec<u8>,
    body_filled: usize,
    /// Plaintext of the last record, of which `ready` has not been read yet.
    plain: Vec<u8>,
    ready: std::ops::Range<usize>,
}

impl<R> SecureReader<R> {
    fn new(inner: R, key: OpenKey) -> Self {
        Self {
            inner,
            key,
            length: [0; LENGTH_SIZE],
            length_filled: 0,
            body: Vec::new(),
            body_filled: 0,
            plain: Vec::new(),
            ready: 0..0,
        }
    }

    /// Stop decrypting. Fails unless everything received so far has been read.
    pub fn into_inner(self) -> UsbIpResult<R> {
        if self.ready.is_empty() && self.length_filled == 0 {
            Ok(self.inner)
        } else {
            Err(encryption_error("unexpected data at the end of the encrypted part"))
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
                out.put_slice(&this.plain[this.ready.start..this.ready.start + n]);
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
                let len = usize::from(u16::from_be_bytes(this.length));
                if len <= TAG_SIZE {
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
                if this.plain.len() < this.body.len() {
                    this.plain.resize(this.body.len(), 0);
                }
                let len = this
                    .key
                    .open_into(&this.body, &mut this.plain)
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
    key: SealKey,
    buf: Vec<u8>,
}

impl<W> SecureWriter<W> {
    fn new(inner: W, key: SealKey) -> Self {
        Self { inner, key, buf: Vec::new() }
    }

    pub fn get_ref(&self) -> &W {
        &self.inner
    }

    /// Stop encrypting.
    pub fn into_inner(self) -> W {
        self.inner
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

impl<R> WireReader<R> {
    /// End encryption after the operation phase, see [`Mode::Plain`].
    pub fn into_plain(self) -> UsbIpResult<Self> {
        match self {
            Self::Plain(inner) => Ok(Self::Plain(inner)),
            Self::Secure(reader) => reader.into_inner().map(Self::Plain),
        }
    }
}

/// Write half of a connection that may or may not be encrypted.
pub enum WireWriter<W> {
    Plain(W),
    Secure(Box<SecureWriter<W>>),
}

impl<W> WireWriter<W> {
    /// End encryption after the operation phase, see [`Mode::Plain`].
    pub fn into_plain(self) -> Self {
        match self {
            Self::Plain(inner) => Self::Plain(inner),
            Self::Secure(writer) => Self::Plain(writer.into_inner()),
        }
    }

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
pub struct WireEncoder(Option<SealKey>);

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
#[path = "secure_tests.rs"]
mod tests;
