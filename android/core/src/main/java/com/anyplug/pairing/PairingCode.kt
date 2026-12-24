package com.anyplug.pairing

import java.security.SecureRandom
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.PBEKeySpec

/** Twelve symbols, 60 random bits, that one computer shows and the other one asks for. */
class PairingCode private constructor(private val symbols: String) {
    /** For people, such as `7K2M-Q9XD-4HVT`. */
    val text: String get() = symbols.chunked(GROUP).joinToString("-")

    /** The pre-shared key of the handshake. Slow on purpose; not for the main thread. */
    fun deriveKey(): ByteArray {
        val spec = PBEKeySpec(symbols.toCharArray(), SALT.toByteArray(), ITERATIONS, 8 * KEY_SIZE)
        return SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256").generateSecret(spec).encoded
    }

    override fun toString(): String = "PairingCode(..)"

    companion object {
        /** Crockford's base 32: no I, L, O and U. */
        private const val ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"
        private const val LENGTH = 12
        private const val GROUP = 4
        private const val SALT = "AnyPlug pairing 1"
        private const val ITERATIONS = 100_000

        fun generate(): PairingCode {
            val random = SecureRandom()
            return PairingCode(String(CharArray(LENGTH) { ALPHABET[random.nextInt(ALPHABET.length)] }))
        }

        /** Accepts lower case, any grouping and the usual misreadings. Null if it is no code. */
        fun parse(input: String): PairingCode? {
            val symbols = input.filterNot { it.isWhitespace() || it == '-' }.map {
                when (val c = if (it in 'a'..'z') it - 32 else it) {
                    'O' -> '0'
                    'I', 'L' -> '1'
                    else -> c
                }
            }
            if (symbols.size != LENGTH || symbols.any { it !in ALPHABET }) return null
            return PairingCode(symbols.joinToString(""))
        }
    }
}
