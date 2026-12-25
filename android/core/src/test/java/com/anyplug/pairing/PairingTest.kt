package com.anyplug.pairing

import com.anyplug.protocol.UsbIpWire
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.security.KeyFactory
import java.security.spec.PKCS8EncodedKeySpec
import java.security.spec.X509EncodedKeySpec
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import javax.crypto.KeyAgreement

class PairingTest {
    @get:Rule
    val folder = TemporaryFolder()

    /** The test vector of PROTOCOL.md, 5.4. */
    @Test
    fun `the code is stretched as specified`() {
        assertEquals(
            "449e5ee70aa8eb1a707b07e082e27ad33e6360d39f13ddbf03a2e162ff15354d",
            PairingCode.parse("7K2M-Q9XD-4HVT")!!.deriveKey().toHex(),
        )
    }

    @Test
    fun `codes survive being typed`() {
        val code = PairingCode.generate()
        assertNotEquals(code.text, PairingCode.generate().text)
        assertEquals(14, code.text.length)
        val sloppy = code.text.replace('-', ' ').replace('0', 'o').replace('1', 'l').lowercase()
        assertEquals(code.text, PairingCode.parse(sloppy)!!.text)
        for (bad in listOf("", "7K2M-Q9XD", "7K2M-Q9XD-4HVT-0", "7K2M-Q9XD-4HU!")) {
            assertNull(bad, PairingCode.parse(bad))
        }
    }

    /** Against the implementation of the JDK, which Android does not have everywhere. */
    @Test
    fun `key agreement matches another implementation`() {
        val prefix = "302e020100300506032b656e04220420".hexToBytesOrNull()!!
        val publicPrefix = "302a300506032b656e032100".hexToBytesOrNull()!!
        val keys = KeyFactory.getInstance("X25519")
        repeat(20) {
            val (own, other) = Identity.generate() to Identity.generate()
            val agreement = KeyAgreement.getInstance("X25519")
            agreement.init(keys.generatePrivate(PKCS8EncodedKeySpec(prefix + own.toHex().hexToBytesOrNull()!!)))
            val remote = X509EncodedKeySpec(publicPrefix + other.publicKey.toByteArray())
            agreement.doPhase(keys.generatePublic(remote), true)
            val expected = agreement.generateSecret()
            assertArrayEquals(expected, own.agree(other.publicKey.toByteArray()))
            assertArrayEquals(expected, other.agree(own.publicKey.toByteArray()))
        }
    }

    @Test
    fun `sessions carry data both ways`() {
        val (phone, desk) = Identity.generate() to Identity.generate()
        connected { server, client ->
            val accepted = CompletableFuture.supplyAsync {
                assertEquals(UsbIpWire.OP_REQ_SESSION, server.request())
                acceptSession(server.input, server.output, phone) { it == desk.publicKey }
            }
            val session = openSession(client.input, client.output, desk) { it == phone.publicKey }
            val other = accepted.get(5, TimeUnit.SECONDS)!!
            assertEquals(phone.publicKey, session.remoteKey)
            assertEquals(desk.publicKey, other.remoteKey)

            val big = ByteArray(200_000) { (it * 31).toByte() }
            val received = CompletableFuture.supplyAsync {
                UsbIpWire.readExactly(other.input, big.size)
            }
            session.output.write(big)
            assertArrayEquals(big, received.get(5, TimeUnit.SECONDS))
            other.output.write(byteArrayOf(1, 2, 3))
            assertArrayEquals(byteArrayOf(1, 2, 3), UsbIpWire.readExactly(session.input, 3))
        }
    }

    @Test
    fun `an unknown client is refused and an unknown server not told who we are`() {
        val (phone, desk) = Identity.generate() to Identity.generate()
        connected { server, client ->
            val accepted = CompletableFuture.supplyAsync {
                server.request()
                acceptSession(server.input, server.output, phone) { false } == null
            }
            assertThrows(SessionRefused::class.java) {
                openSession(client.input, client.output, desk) { true }
            }
            assertTrue(accepted.get(5, TimeUnit.SECONDS))
        }
        connected { server, client ->
            val sent = CompletableFuture.supplyAsync {
                server.request()
                runCatching { acceptSession(server.input, server.output, phone) { true } }
                    .exceptionOrNull()
            }
            assertThrows(UnknownServer::class.java) {
                openSession(client.input, client.output, desk) { false }
            }
            client.close()
            assertTrue(sent.get(5, TimeUnit.SECONDS) is java.io.EOFException)
        }
    }

    @Test
    fun `pairing works once and only with the code`() {
        val (phone, desk) = Identity.generate() to Identity.generate()
        val window = PairingWindow()
        val clients = ArrayList<Peer>()
        fun pair(code: PairingCode): Result<Peer> {
            var result: Result<Peer>? = null
            connected { server, client ->
                val served = CompletableFuture.supplyAsync {
                    assertEquals(UsbIpWire.OP_REQ_PAIR, server.request())
                    acceptPairing(server.input, server.output, phone, window, "phone", clients::add)
                }
                result = runCatching {
                    requestPairing(client.input, client.output, desk, code, "desk\u0007")
                }
                assertEquals(result!!.isSuccess, served.get(5, TimeUnit.SECONDS) != null)
            }
            return result!!
        }

        assertTrue(pair(PairingCode.generate()).exceptionOrNull() is SessionRefused)
        val code = window.open()
        assertTrue(pair(PairingCode.generate()).exceptionOrNull() is SessionRefused)
        assertTrue(window.isOpen)
        assertEquals(Peer(phone.publicKey, "phone"), pair(code).getOrThrow())
        assertEquals(listOf(Peer(desk.publicKey, "desk")), clients)
        assertTrue(pair(code).isFailure)
        assertEquals(1, clients.size)
    }

    @Test
    fun `a code expires and does not survive guessing`() {
        var now = 0L
        val window = PairingWindow { now }
        window.open(lifetimeMs = 1000)
        now = 999
        assertNotNull(window.attempt { it })
        assertNull("used up", window.attempt { it })

        window.open(lifetimeMs = 1000)
        now = 1999
        assertNull(window.attempt { it })

        window.open()
        repeat(PairingWindow.MAX_FAILURES) {
            assertTrue(window.isOpen)
            assertNull(window.attempt<Unit> { throw SecurityFailure("wrong") })
        }
        assertNull(window.attempt { it })
    }

    @Test
    fun `records cannot be changed, repeated or cut`() {
        val key = ByteArray(32) { it.toByte() }
        val sent = ByteArrayOutputStream()
        SecureOutputStream(sent, CipherState(key)).apply {
            write("one".toByteArray())
            write("two".toByteArray())
        }
        val record = 2 + 3 + TAG_SIZE
        val bytes = sent.toByteArray()
        assertEquals(2 * record, bytes.size)
        fun read(data: ByteArray) =
            String(SecureInputStream(ByteArrayInputStream(data), CipherState(key)).readBytes())

        assertEquals("onetwo", read(bytes))
        assertThrows(SecurityFailure::class.java) {
            read(bytes.copyOf().also { it[4] = (it[4] + 1).toByte() })
        }
        assertThrows(SecurityFailure::class.java) {
            read(bytes.copyOf(record) + bytes.copyOf(record))
        }
        assertThrows(java.io.EOFException::class.java) { read(bytes.copyOf(record + 5)) }
        assertThrows(SecurityFailure::class.java) { read(byteArrayOf(0, 16) + ByteArray(16)) }
    }

    @Test
    fun `the store survives a restart`() {
        val store = PairingStore(folder.root)
        val (desk, couch) = List(2) { Identity.generate().publicKey }
        store.addClient(desk, "desk\tserver\n")
        store.addServer(couch, "couch", "10.0.0.2:3240")
        store.recordAddress(couch, "couch.lan:3240")

        val again = PairingStore(folder.root)
        assertEquals(store.identity.publicKey, again.identity.publicKey)
        assertEquals(listOf(Peer(desk, "deskserver")), again.clients)
        assertEquals(
            listOf(Peer(couch, "couch", listOf("couch.lan:3240", "10.0.0.2:3240"))),
            again.servers,
        )
        again.removeClient(desk)
        assertTrue(again.clients.isEmpty() && !again.isClient(desk))
        assertTrue(PairingStore(folder.root).clients.isEmpty())
    }

    private class End(private val socket: Socket) {
        val input: InputStream = socket.getInputStream()
        val output: OutputStream = socket.getOutputStream()

        init {
            socket.soTimeout = 5_000
        }

        fun request(): Int = UsbIpWire.decodeOpCommon(UsbIpWire.readExactly(input, 8)).code
        fun close() = socket.close()
    }

    private fun connected(block: (server: End, client: End) -> Unit) {
        ServerSocket(0, 1, InetAddress.getLoopbackAddress()).use { listener ->
            Socket(listener.inetAddress, listener.localPort).use { client ->
                listener.accept().use { block(End(it), End(client)) }
            }
        }
    }
}
