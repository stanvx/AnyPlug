package com.anyplug.client

import com.anyplug.pairing.Identity
import com.anyplug.pairing.PairingCode
import com.anyplug.pairing.Peer
import com.anyplug.pairing.PublicKey
import com.anyplug.pairing.SessionRefused
import com.anyplug.pairing.UnknownServer
import com.anyplug.pairing.openSession
import com.anyplug.pairing.requestPairing
import com.anyplug.protocol.UsbIpWire
import java.io.BufferedInputStream
import java.io.Closeable
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetSocketAddress
import java.net.Socket

/** Address under which a server is remembered. */
fun serverAddress(host: String, port: Int): String = "${host.trim().lowercase()}:$port"

/**
 * A connection to a server that has not imported anything yet.
 *
 * @property server the proven key of a paired server. Null if the connection is
 *   neither encrypted nor authenticated; then nothing beyond a reply has been
 *   read from [socket], so that the kernel can take it over.
 */
class ServerLink private constructor(
    val socket: Socket,
    val input: InputStream,
    val output: OutputStream,
    val server: PublicKey?,
) : Closeable by socket {

    fun listDevices(): List<UsbIpWire.DeviceRecord> {
        output.write(UsbIpWire.encodeOpCommon(UsbIpWire.OP_REQ_DEVLIST))
        output.flush()
        val reply = UsbIpWire.decodeOpCommon(UsbIpWire.readExactly(input, UsbIpWire.OP_COMMON_SIZE))
        if (reply.code != UsbIpWire.OP_REP_DEVLIST) {
            throw IOException("The server does not speak USB/IP.")
        }
        if (reply.status == UsbIpWire.ST_NA) throw IOException(PAIR_FIRST)
        if (reply.status != UsbIpWire.ST_OK) {
            throw IOException("The server refused to list its devices (status ${reply.status}).")
        }
        return UsbIpWire.readDeviceList(input)
    }

    companion object {
        const val PAIR_FIRST = "This server only accepts paired devices. Pair with it first."
        private const val TIMEOUT_MS = 10_000

        /**
         * Connect, encrypted if [servers] has the server.
         *
         * An unknown server may be one that knows nothing of pairing, and is used
         * without protection. That never happens at an address where a paired
         * server was reached before: an attacker could cause it.
         */
        fun open(host: String, port: Int, identity: Identity, servers: List<Peer>): ServerLink {
            val address = serverAddress(host, port)
            if (servers.isNotEmpty()) {
                try {
                    return openPaired(host, port, identity, servers)
                } catch (e: IOException) {
                    val refused = e is SessionRefused || e is UnknownServer
                    if (!refused || servers.any { address in it.addresses }) throw e
                }
            }
            val socket = connect(host, port)
            return ServerLink(socket, socket.getInputStream(), socket.getOutputStream(), null)
        }

        /** Pair with the server that shows [code]. */
        fun pair(
            host: String,
            port: Int,
            identity: Identity,
            code: PairingCode,
            ownName: String,
        ): Peer = connect(host, port).use {
            requestPairing(it.getInputStream(), it.getOutputStream(), identity, code, ownName)
        }

        private fun openPaired(
            host: String,
            port: Int,
            identity: Identity,
            servers: List<Peer>,
        ): ServerLink {
            val socket = connect(host, port)
            try {
                val session = openSession(
                    BufferedInputStream(socket.getInputStream(), 16 * 1024),
                    socket.getOutputStream(),
                    identity,
                ) { key -> servers.any { it.key == key } }
                return ServerLink(socket, session.input, session.output, session.remoteKey)
            } catch (e: Exception) {
                socket.close()
                throw e
            }
        }

        private fun connect(host: String, port: Int): Socket {
            val socket = Socket()
            try {
                socket.tcpNoDelay = true
                socket.keepAlive = true
                socket.soTimeout = TIMEOUT_MS
                socket.connect(InetSocketAddress(host, port), TIMEOUT_MS)
                return socket
            } catch (e: IOException) {
                socket.close()
                throw IOException("Could not reach $host on port $port.", e)
            }
        }
    }
}

/** Pass on everything as it arrives, until one side ends. */
internal fun relay(from: InputStream, to: OutputStream) {
    val buffer = ByteArray(64 * 1024)
    while (true) {
        val size = from.read(buffer)
        if (size < 0) return
        to.write(buffer, 0, size)
        to.flush()
    }
}
