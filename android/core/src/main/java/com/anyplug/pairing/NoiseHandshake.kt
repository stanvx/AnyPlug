package com.anyplug.pairing

import com.google.crypto.tink.subtle.X25519
import java.io.IOException
import java.security.GeneralSecurityException
import java.security.InvalidKeyException
import java.security.MessageDigest
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

/** The connection is not, or no longer, protected. It must not be used any more. */
open class SecurityFailure(message: String, cause: Throwable? = null) : IOException(message, cause)

/** The server is a different computer than the ones this device is paired with. */
class UnknownServer(message: String) : SecurityFailure(message)

const val KEY_SIZE = 32
const val TAG_SIZE = 16

/** An X25519 key pair. The private half never leaves this class except to be stored. */
class Identity(private val privateKey: ByteArray) {
    val publicKey: PublicKey = PublicKey(X25519.publicFromPrivate(privateKey))

    internal fun agree(remote: ByteArray): ByteArray = try {
        X25519.computeSharedSecret(privateKey, remote)
    } catch (e: InvalidKeyException) {
        // A key of low order, which honest peers never have.
        throw SecurityFailure("the other computer sent an invalid key", e)
    }

    /** The private half, to store it or to hand it to our own helper process. */
    internal fun toHex(): String = privateKey.toHex()

    companion object {
        fun generate(): Identity = Identity(X25519.generatePrivateKey())
    }
}

/** Identifies an installation of AnyPlug. */
class PublicKey(private val bytes: ByteArray) {
    init {
        require(bytes.size == KEY_SIZE) { "a key has $KEY_SIZE bytes" }
    }

    internal fun toByteArray(): ByteArray = bytes.copyOf()

    fun toHex(): String = bytes.toHex()

    /** Short form for people to tell keys apart, the same as in the desktop programs. */
    val fingerprint: String
        get() = sha256(bytes).copyOf(8).toHex()

    override fun equals(other: Any?): Boolean =
        other is PublicKey && MessageDigest.isEqual(bytes, other.bytes)

    override fun hashCode(): Int = bytes.contentHashCode()
    override fun toString(): String = "PublicKey($fingerprint)"

    companion object {
        /** Null if [text] is not a key. */
        fun fromHex(text: String): PublicKey? =
            text.hexToBytesOrNull()?.takeIf { it.size == KEY_SIZE }?.let(::PublicKey)
    }
}

/**
 * AES-256-GCM with the counter nonces that Noise prescribes: four zero bytes
 * and a 64-bit big-endian number that grows with each message. Not thread-safe.
 */
class CipherState internal constructor(key: ByteArray) {
    private val key = SecretKeySpec(key, "AES")
    private val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    private val nonce = ByteArray(12)
    private var counter = 0L

    private fun start(mode: Int, associatedData: ByteArray) {
        // Noise reserves the largest one. Nobody lives long enough to get there.
        if (counter == -1L) throw SecurityFailure("nonces exhausted")
        for (i in 0 until 8) nonce[4 + i] = (counter ushr (56 - 8 * i)).toByte()
        counter++
        cipher.init(mode, key, GCMParameterSpec(8 * TAG_SIZE, nonce))
        if (associatedData.isNotEmpty()) cipher.updateAAD(associatedData)
    }

    /** Write ciphertext and tag to [out], and return their size. */
    fun seal(
        data: ByteArray,
        offset: Int,
        length: Int,
        out: ByteArray,
        outOffset: Int,
        associatedData: ByteArray = NONE,
    ): Int = try {
        start(Cipher.ENCRYPT_MODE, associatedData)
        cipher.doFinal(data, offset, length, out, outOffset)
    } catch (e: GeneralSecurityException) {
        throw SecurityFailure("encryption failed", e)
    }

    /** Check and decrypt [length] bytes, tag included, and return the size of the plaintext. */
    fun open(
        data: ByteArray,
        length: Int,
        out: ByteArray,
        associatedData: ByteArray = NONE,
    ): Int = try {
        start(Cipher.DECRYPT_MODE, associatedData)
        cipher.doFinal(data, 0, length, out, 0)
    } catch (e: GeneralSecurityException) {
        throw SecurityFailure("a message is damaged or forged", e)
    }

    private companion object {
        val NONE = ByteArray(0)
    }
}

/** Keys for the two directions of a connection, as seen from one end. */
class TransportKeys(val send: CipherState, val receive: CipherState)

/**
 * One side of `Noise_XX_25519_AESGCM_SHA256`, or with [psk3] of
 * `Noise_XXpsk3_25519_AESGCM_SHA256` ([revision 34](https://noiseprotocol.org/noise.html)).
 *
 * The three messages are written and read alternately, the initiator writes
 * first. PROTOCOL.md, section 5, says how AnyPlug uses them.
 */
class NoiseHandshake(
    private val initiator: Boolean,
    private val identity: Identity,
    prologue: ByteArray,
    private val psk3: Boolean = false,
    private val ephemeral: Identity = Identity.generate(),
) {
    private var chainingKey: ByteArray
    private var hash: ByteArray
    private var cipher: CipherState? = null
    private var step = 0
    private var remoteEphemeral = ByteArray(0)
    private var remoteStatic = ByteArray(0)

    /** Has to be set before the third message is written or read. */
    var psk: ByteArray? = null

    init {
        val name = if (psk3) "Noise_XXpsk3_25519_AESGCM_SHA256" else "Noise_XX_25519_AESGCM_SHA256"
        // Names of up to 32 bytes are padded with zeros instead of hashed.
        hash = name.toByteArray(Charsets.US_ASCII).copyOf(HASH_SIZE)
        chainingKey = hash
        mixHash(prologue)
    }

    /** The permanent key of the other side, known after the second or third message. */
    val remoteKey: PublicKey
        get() = PublicKey(remoteStatic)

    fun write(payload: ByteArray = ByteArray(0)): ByteArray {
        check((step % 2 == 0) == initiator) { "not our turn" }
        val message = when (step++) {
            0 -> writeEphemeral()
            1 -> {
                val key = writeEphemeral()
                mixKey(ephemeral.agree(remoteEphemeral)) // ee
                val static = seal(identity.publicKey.toByteArray())
                mixKey(identity.agree(remoteEphemeral)) // es
                key + static
            }
            2 -> {
                val static = seal(identity.publicKey.toByteArray())
                mixKey(identity.agree(remoteEphemeral)) // se
                mixPsk()
                static
            }
            else -> error("the handshake is over")
        }
        return message + seal(payload)
    }

    /** Returns the payload. */
    fun read(message: ByteArray): ByteArray {
        check((step % 2 == 0) != initiator) { "not our turn" }
        val rest = Cursor(message)
        when (step++) {
            0 -> readEphemeral(rest)
            1 -> {
                readEphemeral(rest)
                mixKey(ephemeral.agree(remoteEphemeral)) // ee
                remoteStatic = open(rest.take(KEY_SIZE + TAG_SIZE))
                mixKey(ephemeral.agree(remoteStatic)) // es
            }
            2 -> {
                remoteStatic = open(rest.take(KEY_SIZE + TAG_SIZE))
                mixKey(ephemeral.agree(remoteStatic)) // se
                mixPsk()
            }
            else -> error("the handshake is over")
        }
        return open(rest.takeAll())
    }

    /** The keys for what follows the third message. */
    fun finish(): TransportKeys {
        check(step == 3) { "the handshake is not over" }
        val (first, second) = hkdf(ByteArray(0), 2)
        val toServer = CipherState(first)
        val toClient = CipherState(second)
        return if (initiator) TransportKeys(toServer, toClient) else TransportKeys(toClient, toServer)
    }

    private fun writeEphemeral(): ByteArray =
        ephemeral.publicKey.toByteArray().also(::mixEphemeral)

    private fun readEphemeral(message: Cursor) {
        remoteEphemeral = message.take(KEY_SIZE).also(::mixEphemeral)
    }

    private fun mixEphemeral(key: ByteArray) {
        mixHash(key)
        // Only in patterns with a pre-shared key.
        if (psk3) mixKey(key)
    }

    private fun mixHash(data: ByteArray) {
        hash = sha256(hash, data)
    }

    private fun mixKey(input: ByteArray) {
        val (chaining, key) = hkdf(input, 2)
        chainingKey = chaining
        cipher = CipherState(key)
    }

    private fun mixPsk() {
        if (!psk3) return
        val (chaining, forHash, key) = hkdf(checkNotNull(psk) { "no pre-shared key" }, 3)
        chainingKey = chaining
        mixHash(forHash)
        cipher = CipherState(key)
    }

    private fun seal(plaintext: ByteArray): ByteArray {
        val cipher = cipher
        val out = if (cipher == null) {
            plaintext
        } else {
            ByteArray(plaintext.size + TAG_SIZE).also {
                cipher.seal(plaintext, 0, plaintext.size, it, 0, associatedData = hash)
            }
        }
        mixHash(out)
        return out
    }

    private fun open(data: ByteArray): ByteArray {
        val cipher = cipher
        val out = if (cipher == null) {
            data
        } else {
            if (data.size < TAG_SIZE) throw SecurityFailure("a handshake message is too short")
            ByteArray(data.size - TAG_SIZE).also { cipher.open(data, data.size, it, hash) }
        }
        mixHash(data)
        return out
    }

    private fun hkdf(input: ByteArray, outputs: Int): List<ByteArray> {
        val secret = hmac(chainingKey, input)
        val result = ArrayList<ByteArray>(outputs)
        var last = ByteArray(0)
        for (i in 1..outputs) {
            last = hmac(secret, last + i.toByte())
            result += last
        }
        return result
    }

    private class Cursor(private val bytes: ByteArray) {
        private var position = 0

        fun take(size: Int): ByteArray {
            if (bytes.size - position < size) {
                throw SecurityFailure("a handshake message is too short")
            }
            position += size
            return bytes.copyOfRange(position - size, position)
        }

        fun takeAll(): ByteArray = take(bytes.size - position)
    }

    private companion object {
        const val HASH_SIZE = 32
    }
}

internal fun identityFromHex(text: String): Identity? =
    text.hexToBytesOrNull()?.takeIf { it.size == KEY_SIZE }?.let(::Identity)

internal fun sha256(vararg parts: ByteArray): ByteArray =
    MessageDigest.getInstance("SHA-256").run {
        parts.forEach(::update)
        digest()
    }

private fun hmac(key: ByteArray, data: ByteArray): ByteArray =
    Mac.getInstance("HmacSHA256").run {
        init(SecretKeySpec(key, "HmacSHA256"))
        doFinal(data)
    }

internal fun ByteArray.toHex(): String = joinToString("") { "%02x".format(it) }

internal fun String.hexToBytesOrNull(): ByteArray? {
    if (length % 2 != 0 || any { Character.digit(it, 16) < 0 || it.code > 127 }) return null
    return ByteArray(length / 2) { substring(2 * it, 2 * it + 2).toInt(16).toByte() }
}
