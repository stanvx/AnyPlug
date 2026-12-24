package com.anyplug.pairing

import java.io.EOFException
import java.io.InputStream
import java.io.OutputStream

/** Largest plaintext in one record. */
internal const val MAX_RECORD = 0xFFFF - TAG_SIZE

/**
 * Decrypts the records of one direction (PROTOCOL.md, 5.2) into a plain stream.
 * [input] should be buffered.
 */
class SecureInputStream(
    private val input: InputStream,
    private val key: CipherState,
) : InputStream() {
    private var body = ByteArray(1024)
    private var plain = ByteArray(1024)
    private var position = 0
    private var end = 0

    override fun read(): Int {
        val one = ByteArray(1)
        return if (read(one, 0, 1) < 0) -1 else one[0].toInt() and 0xFF
    }

    override fun read(into: ByteArray, offset: Int, length: Int): Int {
        if (length == 0) return 0
        if (position == end && !nextRecord()) return -1
        val size = minOf(length, end - position)
        plain.copyInto(into, offset, position, position + size)
        position += size
        return size
    }

    /** At least the rest of the record, which never blocks. */
    override fun available(): Int = end - position

    override fun close() = input.close()

    private fun nextRecord(): Boolean {
        // The end of the stream is only clean between two records.
        val high = input.read()
        if (high < 0) return false
        val low = input.read()
        if (low < 0) throw EOFException("stream ended inside a record")
        val length = (high shl 8) or low
        if (length <= TAG_SIZE) throw SecurityFailure("a record has the invalid length $length")
        if (body.size < length) {
            body = ByteArray(length)
            plain = ByteArray(length)
        }
        var filled = 0
        while (filled < length) {
            val n = input.read(body, filled, length - filled)
            if (n < 0) throw EOFException("stream ended inside a record")
            filled += n
        }
        end = key.open(body, length, plain)
        position = 0
        return true
    }
}

/**
 * Encrypts everything written with one call into as few records as possible,
 * and passes them on with one write. Not thread-safe.
 */
class SecureOutputStream(
    private val output: OutputStream,
    private val key: CipherState,
) : OutputStream() {
    private var buffer = ByteArray(1024)

    override fun write(byte: Int) = write(byteArrayOf(byte.toByte()), 0, 1)

    override fun write(data: ByteArray, offset: Int, length: Int) {
        if (length == 0) return
        val records = (length + MAX_RECORD - 1) / MAX_RECORD
        val size = length + records * (LENGTH_SIZE + TAG_SIZE)
        if (buffer.size < size) buffer = ByteArray(size)
        var at = 0
        var done = 0
        while (done < length) {
            val chunk = minOf(length - done, MAX_RECORD)
            val sealed = chunk + TAG_SIZE
            buffer[at] = (sealed ushr 8).toByte()
            buffer[at + 1] = sealed.toByte()
            key.seal(data, offset + done, chunk, buffer, at + LENGTH_SIZE)
            at += LENGTH_SIZE + sealed
            done += chunk
        }
        output.write(buffer, 0, at)
        // Large transfers are rare; do not keep their memory.
        if (buffer.size > KEEP_BUFFER) buffer = ByteArray(1024)
    }

    override fun flush() = output.flush()
    override fun close() = output.close()

    private companion object {
        const val LENGTH_SIZE = 2
        const val KEEP_BUFFER = 256 * 1024
    }
}
