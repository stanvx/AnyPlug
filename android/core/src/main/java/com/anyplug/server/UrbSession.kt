package com.anyplug.server

import com.anyplug.protocol.UsbIpProtocolException
import com.anyplug.protocol.UsbIpWire
import com.anyplug.protocol.window
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.util.concurrent.LinkedBlockingQueue

/** One transfer requested by the importing machine. */
class Urb internal constructor(
    internal val command: UsbIpWire.Submit,
    val outData: ByteArray,
) {
    val endpoint: Int get() = command.endpoint
    val isIn: Boolean get() = command.isIn
    val length: Int get() = command.length
    val transferFlags: Int get() = command.transferFlags
    val setup: ByteArray get() = command.setup

    /** Set once nobody is waiting for the result any more. */
    @Volatile
    var abandoned: Boolean = false
        internal set

    /** Free for the backend to attach its own bookkeeping. */
    @Volatile
    var backendState: Any? = null
}

/** Receives finished transfers. May be called from any thread. */
fun interface UrbSink {
    /**
     * @param status 0 or a negative errno
     * @param data for IN transfers, a buffer whose first [actualLength] bytes are the payload.
     *   It is only read during the call.
     */
    fun complete(urb: Urb, status: Int, actualLength: Int, data: ByteBuffer?)
}

/** The local USB device as seen by a session. */
interface UrbBackend {
    /** A client has imported the device. Results go to [sink] until [end]. */
    fun begin(sink: UrbSink)

    /** Start a transfer without blocking on its completion. */
    fun submit(urb: Urb)

    /** Stop a transfer. When this returns, a queued transfer no longer consumes device data. */
    fun cancel(urb: Urb)

    /** The client is gone. Returns once outstanding transfers have drained. */
    fun end()
}

/**
 * Runs the URB phase of one USB/IP connection.
 *
 * The calling thread reads commands, the [backend] completes transfers on its
 * own threads, and a single writer thread owns the output stream. A transfer
 * that never finishes, such as an idle interrupt IN, therefore holds up
 * nothing else.
 *
 * Unlink rule: a sequence number is answered exactly once. Whoever removes
 * the entry from [pending] first (completion or unlink) decides whether the
 * answer is RET_SUBMIT or RET_UNLINK, and a completion queues its reply while
 * still holding the lock, so RET_SUBMIT always precedes the RET_UNLINK that
 * reports the transfer as already finished.
 */
class UrbSession(
    private val input: InputStream,
    private val output: OutputStream,
    private val backend: UrbBackend,
    private val closeTransport: () -> Unit,
    private val onThreadStart: () -> Unit = {},
    private val log: (String) -> Unit = {},
) : UrbSink {
    private val lock = Any()
    private val pending = HashMap<Int, Urb>()
    private var pendingBytes = 0L
    private val outbox = LinkedBlockingQueue<ByteArray>()

    /** Serve commands until the peer disconnects or the transport is closed. */
    fun run() {
        onThreadStart()
        val writer = Thread({ writeLoop() }, "usbip-writer").apply { start() }
        backend.begin(this)
        try {
            readLoop()
        } catch (e: IOException) {
            log("session ended: ${e.message}")
        } finally {
            closeTransport()
            val abandoned = synchronized(lock) {
                pending.values.toList().also {
                    pending.clear()
                    pendingBytes = 0
                }
            }
            abandoned.forEach { it.abandoned = true }
            abandoned.forEach { backend.cancel(it) }
            backend.end()
            outbox.clear()
            outbox.put(STOP)
            writer.join(WRITER_JOIN_MS)
        }
    }

    private fun readLoop() {
        val header = ByteArray(UsbIpWire.HEADER_SIZE)
        while (UsbIpWire.readFullyOrEof(input, header)) {
            when (val command = UsbIpWire.decodeCommand(header)) {
                is UsbIpWire.Submit -> onSubmit(command)
                is UsbIpWire.Unlink -> onUnlink(command)
            }
            if (outbox.size > MAX_QUEUED_REPLIES) {
                throw UsbIpProtocolException("peer is not reading replies")
            }
        }
    }

    private fun onSubmit(command: UsbIpWire.Submit) {
        // The payload is on the wire whether or not the transfer is accepted.
        val outData = if (!command.isIn && command.length > 0) {
            UsbIpWire.readExactly(input, command.length)
        } else {
            NO_BYTES
        }
        // Newer peers send -1 for "not isochronous", so only positive counts matter.
        if (command.numberOfPackets > 0) {
            UsbIpWire.readExactly(input, command.numberOfPackets * UsbIpWire.ISO_DESCRIPTOR_SIZE)
            outbox.add(refusal(command, UsbIpWire.EINVAL))
            return
        }
        if (command.length > MAX_TRANSFER) {
            outbox.add(refusal(command, UsbIpWire.EMSGSIZE))
            return
        }

        val urb = Urb(command, outData)
        val accepted = synchronized(lock) {
            if (pending.containsKey(command.seqnum)) {
                throw UsbIpProtocolException("sequence number ${command.seqnum} is already in use")
            }
            val fits = pending.size < MAX_PENDING && pendingBytes + command.length <= MAX_PENDING_BYTES
            if (fits) {
                pending[command.seqnum] = urb
                pendingBytes += command.length
            }
            fits
        }
        if (!accepted) {
            outbox.add(refusal(command, UsbIpWire.ENOMEM))
            return
        }
        try {
            backend.submit(urb)
        } catch (e: RuntimeException) {
            // Whatever went wrong locally, the peer still gets an answer.
            log("submit failed: $e")
            complete(urb, UsbIpWire.EPROTO, 0, null)
        }
    }

    private fun onUnlink(command: UsbIpWire.Unlink) {
        val urb = synchronized(lock) {
            pending.remove(command.targetSeqnum)?.also {
                pendingBytes -= it.length
                it.abandoned = true
            }
        }
        if (urb == null) {
            outbox.add(UsbIpWire.encodeRetUnlink(command.seqnum, UsbIpWire.ST_OK))
            return
        }
        // Cancel before replying, so a transfer the peer submits next cannot
        // lose data to the one it has just given up on.
        backend.cancel(urb)
        outbox.add(UsbIpWire.encodeRetUnlink(command.seqnum, UsbIpWire.ECONNRESET))
    }

    override fun complete(urb: Urb, status: Int, actualLength: Int, data: ByteBuffer?) {
        if (urb.abandoned) return
        val actual = actualLength.coerceIn(0, urb.length)
        val shortIsError = urb.transferFlags and UsbIpWire.URB_SHORT_NOT_OK != 0
        val finalStatus =
            if (status == 0 && urb.isIn && shortIsError && actual < urb.length) {
                UsbIpWire.EREMOTEIO
            } else {
                status
            }
        val payload = if (urb.isIn && data != null) actual else 0
        val reply = UsbIpWire.beginRetSubmit(
            seqnum = urb.command.seqnum,
            status = finalStatus,
            actualLength = if (urb.isIn) payload else actual,
            payloadSize = payload,
        )
        if (payload > 0) {
            reply.put(data!!.duplicate().window(0, payload))
        }
        synchronized(lock) {
            // Lost the race against an unlink, or completed twice: stay silent.
            if (pending[urb.command.seqnum] !== urb) return
            pending.remove(urb.command.seqnum)
            pendingBytes -= urb.length
            outbox.add(reply.array())
        }
    }

    private fun writeLoop() {
        onThreadStart()
        try {
            while (true) {
                val message = outbox.take()
                if (message === STOP) return
                output.write(message)
                output.flush()
            }
        } catch (e: IOException) {
            log("write failed: ${e.message}")
            // Unblocks the reader, which then tears the session down.
            closeTransport()
        }
    }

    private fun refusal(command: UsbIpWire.Submit, status: Int): ByteArray =
        UsbIpWire.beginRetSubmit(command.seqnum, status, actualLength = 0).array()

    companion object {
        /** Larger than any request the Linux storage stack issues by default. */
        const val MAX_TRANSFER = 4 * 1024 * 1024
        const val MAX_PENDING = 512
        const val MAX_PENDING_BYTES = 32L * 1024 * 1024
        private const val MAX_QUEUED_REPLIES = 4 * MAX_PENDING
        private const val WRITER_JOIN_MS = 1_000L
        private val NO_BYTES = ByteArray(0)
        private val STOP = ByteArray(0)
    }
}
