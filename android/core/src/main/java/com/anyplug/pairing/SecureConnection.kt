package com.anyplug.pairing

import com.anyplug.protocol.UsbIpProtocolException
import com.anyplug.protocol.UsbIpWire
import java.io.InputStream
import java.io.OutputStream

/** Both directions of an encrypted connection to a computer that has proven its key. */
class SecureConnection(
    val input: SecureInputStream,
    val output: SecureOutputStream,
    val remoteKey: PublicKey,
)

/** The other side answered with a refusal instead of taking part. */
class SessionRefused(message: String) : java.io.IOException(message)

private const val MAX_HANDSHAKE_MESSAGE = 1024
private const val MODE_ENCRYPTED = 0
private const val MODE_PLAIN = 1
private const val VERDICT_ACCEPTED = 0
private const val VERDICT_NOT_PAIRED = 1
private const val VERDICT_NOT_PLAIN = 2

/** Ties the handshake to this protocol and to the kind of request. */
private fun prologue(request: Int): ByteArray =
    "AnyPlug USB/IP 1".toByteArray(Charsets.US_ASCII) + UsbIpWire.encodeOpCommon(request)

// ---- Server ---------------------------------------------------------------

/**
 * Serve a session, after its request header has been read.
 *
 * @return null if the client was refused, which it has been told
 */
fun acceptSession(
    input: InputStream,
    output: OutputStream,
    identity: Identity,
    isPaired: (PublicKey) -> Boolean,
): SecureConnection? {
    val request = UsbIpWire.OP_REQ_SESSION
    val noise = NoiseHandshake(initiator = false, identity, prologue(request))
    noise.read(readFrame(input))
    output.write(UsbIpWire.encodeOpCommon(UsbIpWire.OP_REP_SESSION) + frame(noise.write()))
    output.flush()
    val mode = noise.read(readFrame(input)).firstOrNull()?.toInt()
    if (mode != MODE_ENCRYPTED && mode != MODE_PLAIN) {
        throw UsbIpProtocolException("unknown session mode $mode")
    }
    val keys = noise.finish()
    val verdict = when {
        !isPaired(noise.remoteKey) -> VERDICT_NOT_PAIRED
        // It would save little here, and there is no option for it.
        mode == MODE_PLAIN -> VERDICT_NOT_PLAIN
        else -> VERDICT_ACCEPTED
    }
    val secureOutput = SecureOutputStream(output, keys.send)
    secureOutput.write(verdict)
    secureOutput.flush()
    if (verdict != VERDICT_ACCEPTED) return null
    return SecureConnection(SecureInputStream(input, keys.receive), secureOutput, noise.remoteKey)
}

/**
 * Serve an attempt to pair, after its request header has been read.
 *
 * @param remember stores the new client. It runs before the client is told that
 *   it worked.
 * @return the client, or null if there was no code or a wrong one
 */
fun acceptPairing(
    input: InputStream,
    output: OutputStream,
    identity: Identity,
    window: PairingWindow,
    ownName: String,
    remember: (Peer) -> Unit,
): Peer? {
    if (!window.isOpen) {
        output.write(UsbIpWire.encodeOpCommon(UsbIpWire.OP_REP_PAIR, UsbIpWire.ST_NA))
        output.flush()
        return null
    }
    val request = UsbIpWire.OP_REQ_PAIR
    val noise = NoiseHandshake(initiator = false, identity, prologue(request), psk3 = true)
    noise.read(readFrame(input))
    output.write(UsbIpWire.encodeOpCommon(UsbIpWire.OP_REP_PAIR) + frame(noise.write()))
    output.flush()
    val message = readFrame(input)
    val client = window.attempt { key ->
        noise.psk = key
        val name = String(noise.read(message), Charsets.UTF_8)
        Peer(noise.remoteKey, cleanName(name))
    }
    if (client == null) {
        output.write(UsbIpWire.encodeOpCommon(UsbIpWire.OP_REP_PAIR, UsbIpWire.ST_ERROR))
        output.flush()
        return null
    }
    remember(client)
    output.write(UsbIpWire.encodeOpCommon(UsbIpWire.OP_REP_PAIR))
    SecureOutputStream(output, noise.finish().send).apply {
        write(cleanName(ownName).toByteArray())
        flush()
    }
    return client
}

// ---- Client ---------------------------------------------------------------

/**
 * Open a session with a server.
 *
 * @param isExpected decides about the key of the server. This device has not
 *   told the server who it is until then.
 * @throws SessionRefused if the server cannot do this, or does not know us
 * @throws UnknownServer if [isExpected] says no
 */
fun openSession(
    input: InputStream,
    output: OutputStream,
    identity: Identity,
    isExpected: (PublicKey) -> Boolean,
): SecureConnection {
    val request = UsbIpWire.OP_REQ_SESSION
    val noise = NoiseHandshake(initiator = true, identity, prologue(request))
    output.write(UsbIpWire.encodeOpCommon(request) + frame(noise.write()))
    output.flush()
    if (readReply(input, UsbIpWire.OP_REP_SESSION) != UsbIpWire.ST_OK) {
        throw SessionRefused("The server does not offer paired connections.")
    }
    noise.read(readFrame(input))
    if (!isExpected(noise.remoteKey)) {
        throw UnknownServer(
            "This server has an unknown key (${noise.remoteKey.fingerprint}). It is not a " +
                "computer that you have paired, or it was set up again. Pair with it first.",
        )
    }
    output.write(frame(noise.write(byteArrayOf(MODE_ENCRYPTED.toByte()))))
    output.flush()
    val keys = noise.finish()
    val secureInput = SecureInputStream(input, keys.receive)
    if (secureInput.read() != VERDICT_ACCEPTED) {
        throw SessionRefused("The server no longer knows this device. Pair with it again.")
    }
    return SecureConnection(secureInput, SecureOutputStream(output, keys.send), noise.remoteKey)
}

/** Pair with a server that shows [code]. Slow, because the code is stretched. */
fun requestPairing(
    input: InputStream,
    output: OutputStream,
    identity: Identity,
    code: PairingCode,
    ownName: String,
): Peer {
    val request = UsbIpWire.OP_REQ_PAIR
    val noise = NoiseHandshake(initiator = true, identity, prologue(request), psk3 = true)
    noise.psk = code.deriveKey()
    output.write(UsbIpWire.encodeOpCommon(request) + frame(noise.write()))
    output.flush()
    if (readReply(input, UsbIpWire.OP_REP_PAIR) != UsbIpWire.ST_OK) {
        throw SessionRefused("The server is not waiting for a pairing. Get a new code there.")
    }
    noise.read(readFrame(input))
    output.write(frame(noise.write(cleanName(ownName).toByteArray())))
    output.flush()
    if (readReply(input, UsbIpWire.OP_REP_PAIR) != UsbIpWire.ST_OK) {
        throw SessionRefused("The code is wrong, or this is not the computer that shows it.")
    }
    // Only this proves that the server knows the code.
    val name = ByteArray(MAX_HANDSHAKE_MESSAGE)
    val length = SecureInputStream(input, noise.finish().receive).read(name)
    if (length <= 0) throw SecurityFailure("The server did not finish the pairing.")
    return Peer(noise.remoteKey, cleanName(String(name, 0, length, Charsets.UTF_8)))
}

// ---- Framing --------------------------------------------------------------

private fun frame(message: ByteArray): ByteArray =
    byteArrayOf((message.size ushr 8).toByte(), message.size.toByte()) + message

private fun readFrame(input: InputStream): ByteArray {
    val length = UsbIpWire.readExactly(input, 2).let {
        ((it[0].toInt() and 0xFF) shl 8) or (it[1].toInt() and 0xFF)
    }
    if (length > MAX_HANDSHAKE_MESSAGE) throw UsbIpProtocolException("handshake message too long")
    return UsbIpWire.readExactly(input, length)
}

private fun readReply(input: InputStream, expected: Int): Int {
    val header = ByteArray(UsbIpWire.OP_COMMON_SIZE)
    // The kernel's usbipd hangs up on requests that it does not know.
    val answered = UsbIpWire.readFullyOrEof(input, header)
    val reply = UsbIpWire.decodeOpCommon(header)
    if (!answered || reply.code != expected) {
        throw SessionRefused("The server does not know how to pair. It is not AnyPlug, or too old.")
    }
    return reply.status
}
