package com.anyplug.server

import com.anyplug.pairing.ClientAccess
import com.anyplug.pairing.PublicKey
import com.anyplug.protocol.UsbIpWire
import java.io.BufferedInputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Accepts USB/IP connections and offers one device on them.
 *
 * Plain JVM code: the device itself sits behind [UrbBackend], and anything
 * platform-specific (thread priority, wake locks, socket keepalive) is
 * injected through [Hooks].
 */
class UsbIpListener(
    private val port: Int,
    private val backend: UrbBackend,
    private val describe: () -> UsbIpWire.ExportedDevice,
    private val access: ClientAccess,
    private val hooks: Hooks = Hooks(),
) {
    class Hooks(
        val onClientConnected: () -> Unit = {},
        val onClientDisconnected: () -> Unit = {},
        val onTransferThread: () -> Unit = {},
        val configureSocket: (Socket) -> Unit = {},
        val log: (String) -> Unit = {},
    )

    private val lock = Any()
    private val clients = HashSet<Socket>()

    /** Who uses the device or the list right now. The key is null without pairing. */
    private val users = HashMap<Socket, PublicKey?>()
    private var serverSocket: ServerSocket? = null
    private var closed = false

    /** Held by the connection that has the device imported. */
    private val claimed = AtomicBoolean(false)

    /** Bind the port. Separate from [serve] so callers know when sharing is live. */
    fun bind(): Int {
        val socket = ServerSocket()
        try {
            // Allows a restart while old connections are still in TIME_WAIT.
            socket.reuseAddress = true
            socket.bind(InetSocketAddress(port))
        } catch (e: IOException) {
            socket.close()
            throw IOException("Port $port is not available: ${e.message}", e)
        }
        synchronized(lock) {
            if (closed) {
                socket.close()
                throw IOException("listener is closed")
            }
            serverSocket = socket
        }
        return socket.localPort
    }

    /** Accept clients until [close]. Returns after every connection has finished. */
    fun serve() {
        val server = synchronized(lock) { serverSocket } ?: return
        val threads = ArrayList<Thread>()
        try {
            while (true) {
                val socket = try {
                    server.accept()
                } catch (e: IOException) {
                    if (isClosed()) return
                    throw e
                }
                threads.removeAll { !it.isAlive }
                if (!register(socket)) {
                    socket.close()
                    continue
                }
                threads += Thread({ handle(socket) }, "usbip-client").apply { start() }
            }
        } finally {
            close()
            threads.forEach { it.join(CLIENT_JOIN_MS) }
        }
    }

    /** Stop accepting and disconnect every client. Safe to call from any thread. */
    fun close() {
        val sockets = synchronized(lock) {
            closed = true
            clients.toList()
        }
        runCatching { synchronized(lock) { serverSocket }?.close() }
        sockets.forEach { runCatching { it.close() } }
    }

    /** Disconnect everybody who is not allowed any more, after a change of the pairings. */
    fun endDisallowed() {
        val connected = synchronized(lock) { users.toMap() }
        connected.filterValues { !access.isAllowed(it) }.keys.forEach { runCatching { it.close() } }
    }

    private fun isClosed(): Boolean = synchronized(lock) { closed }

    private fun register(socket: Socket): Boolean = synchronized(lock) {
        if (closed || clients.size >= MAX_CLIENTS) false else clients.add(socket)
    }

    private fun handle(socket: Socket) {
        try {
            socket.tcpNoDelay = true
            socket.soTimeout = HANDSHAKE_TIMEOUT_MS
            handshake(
                socket,
                BufferedInputStream(socket.getInputStream(), INPUT_BUFFER),
                socket.getOutputStream(),
            )
        } catch (e: IOException) {
            hooks.log("connection ended: ${e.message}")
        } catch (e: RuntimeException) {
            hooks.log("connection failed: $e")
        } finally {
            runCatching { socket.close() }
            synchronized(lock) {
                clients.remove(socket)
                users.remove(socket)
            }
        }
    }

    private fun handshake(socket: Socket, input: InputStream, output: OutputStream) {
        val request = readRequest(input, output) ?: return
        when (request.code) {
            UsbIpWire.OP_REQ_PAIR -> access.pair(input, output)
            UsbIpWire.OP_REQ_SESSION -> {
                val session = access.openSession(input, output)
                if (session == null) {
                    hooks.log("refused a computer that is not paired")
                    return
                }
                val inner = readRequest(session.input, session.output) ?: return
                serve(socket, session.input, session.output, inner, session.remoteKey)
            }
            else -> serve(socket, input, output, request, key = null)
        }
    }

    private fun readRequest(input: InputStream, output: OutputStream): UsbIpWire.OpCommon? {
        val header = ByteArray(UsbIpWire.OP_COMMON_SIZE)
        if (!UsbIpWire.readFullyOrEof(input, header)) return null
        val request = UsbIpWire.decodeOpCommon(header)
        if (request.version == UsbIpWire.VERSION) return request
        hooks.log("unsupported version 0x${request.version.toString(16)}")
        output.write(errorFor(request, UsbIpWire.ST_ERROR))
        return null
    }

    private fun serve(
        socket: Socket,
        input: InputStream,
        output: OutputStream,
        request: UsbIpWire.OpCommon,
        key: PublicKey?,
    ) {
        val busId = if (request.code == UsbIpWire.OP_REQ_IMPORT) {
            UsbIpWire.decodeBusId(UsbIpWire.readExactly(input, UsbIpWire.BUSID_SIZE))
        } else {
            null
        }
        // Registered before the check, so that a revocation cannot slip between.
        synchronized(lock) { users[socket] = key }
        if (!access.isAllowed(key)) {
            hooks.log("refused a computer that is not paired")
            output.write(errorFor(request, UsbIpWire.ST_NA))
            return
        }
        when {
            request.code == UsbIpWire.OP_REQ_DEVLIST -> {
                output.write(UsbIpWire.encodeDeviceListReply(listOf(describe())))
                output.flush()
            }
            busId != null -> serveImport(socket, input, output, busId)
            else -> {
                hooks.log("unsupported request 0x${request.code.toString(16)}")
                output.write(errorFor(request, UsbIpWire.ST_NA))
            }
        }
    }

    private fun serveImport(
        socket: Socket,
        input: InputStream,
        output: OutputStream,
        busId: String,
    ) {
        if (busId != describe().record.busId) {
            hooks.log("import refused: no device '$busId'")
            output.write(UsbIpWire.encodeImportError(UsbIpWire.ST_NODEV))
            return
        }
        if (!claimed.compareAndSet(false, true)) {
            hooks.log("import refused: device is in use")
            output.write(UsbIpWire.encodeImportError(UsbIpWire.ST_DEV_BUSY))
            return
        }
        try {
            output.write(UsbIpWire.encodeImportReply(describe().record))
            output.flush()
            // An idle device is silent, so the session itself has no read timeout.
            socket.soTimeout = 0
            hooks.configureSocket(socket)
            hooks.onClientConnected()
            try {
                hooks.log("client imported $busId")
                UrbSession(
                    input = input,
                    output = output,
                    backend = backend,
                    closeTransport = { runCatching { socket.close() } },
                    onThreadStart = hooks.onTransferThread,
                    log = hooks.log,
                ).run()
            } finally {
                hooks.onClientDisconnected()
                hooks.log("client released $busId")
            }
        } finally {
            claimed.set(false)
        }
    }

    /** Request codes carry bit 15; the matching reply code is the same value without it. */
    private fun errorFor(request: UsbIpWire.OpCommon, status: Int): ByteArray =
        UsbIpWire.encodeOpCommon(request.code and 0x7FFF, status)

    private companion object {
        const val HANDSHAKE_TIMEOUT_MS = 5_000
        const val INPUT_BUFFER = 64 * 1024
        const val MAX_CLIENTS = 16
        const val CLIENT_JOIN_MS = 3_000L
    }
}
