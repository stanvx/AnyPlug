package com.anyplug.server

import com.anyplug.pairing.PairedAccess
import com.anyplug.pairing.PairingStore
import com.anyplug.pairing.PairingWindow
import com.anyplug.protocol.UsbIpWire
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.DataInputStream
import java.net.InetAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/** Drives a real listener over loopback the way `usbip` and vhci-hcd would. */
class UsbIpListenerTest {
    private val record = UsbIpWire.DeviceRecord(
        "/sys/bus/usb/devices/1-5", "1-5", 1, 5, 3, 0x1234, 0x5678, 0x0100, 0, 0, 0, 1, 1, 1,
    )
    @get:Rule
    val folder = TemporaryFolder()

    @Volatile
    private var allowUnpaired = true
    private val backend = FakeBackend()
    private val connected = AtomicInteger()
    private val disconnected = CountDownLatch(1)
    private lateinit var listener: UsbIpListener
    private lateinit var server: Thread
    private var port = 0

    @Before
    fun setUp() {
        listener = UsbIpListener(
            port = 0,
            backend = backend,
            describe = {
                UsbIpWire.ExportedDevice(record, listOf(UsbIpWire.InterfaceRecord(3, 0, 0)))
            },
            access = PairedAccess(
                PairingStore(folder.root),
                PairingWindow(),
                ownName = "phone",
                allowUnpaired = { allowUnpaired },
            ),
            hooks = UsbIpListener.Hooks(
                onClientConnected = { connected.incrementAndGet() },
                onClientDisconnected = {
                    connected.decrementAndGet()
                    disconnected.countDown()
                },
            ),
        )
        port = listener.bind()
        server = Thread { listener.serve() }.apply { start() }
    }

    @After
    fun tearDown() {
        listener.close()
        server.join(5_000)
        assertFalse("serve() must return after close()", server.isAlive)
    }

    @Test
    fun `device list is answered and closed`() {
        val peer = Peer()
        peer.send(UsbIpWire.encodeOpCommon(UsbIpWire.OP_REQ_DEVLIST))
        val reply = peer.read(8 + 4 + 312 + 4)
        assertEquals(1, ByteBuffer.wrap(reply).getInt(8))
        assertEquals(-1, peer.input.read())
    }

    @Test
    fun `computers that are not paired are refused unless that is allowed`() {
        allowUnpaired = false
        for ((request, code) in listOf(
            UsbIpWire.encodeOpCommon(UsbIpWire.OP_REQ_DEVLIST) to UsbIpWire.OP_REP_DEVLIST,
            UsbIpWire.encodeImportRequest("1-5") to UsbIpWire.OP_REP_IMPORT,
        )) {
            val peer = Peer()
            peer.send(request)
            val reply = UsbIpWire.decodeOpCommon(peer.read(8))
            assertEquals(UsbIpWire.OpCommon(0x0111, code, UsbIpWire.ST_NA), reply)
            assertEquals(-1, peer.input.read())
        }
    }

    @Test
    fun `switching unpaired computers off ends their sessions`() {
        val peer = Peer().also { it.import() }
        listener.endDisallowed()
        peer.assertNothingElse()
        allowUnpaired = false
        listener.endDisallowed()
        assertTrue(disconnected.await(5, TimeUnit.SECONDS))
    }

    @Test
    fun `unknown bus id is refused with a header`() {
        val peer = Peer()
        peer.send(UsbIpWire.encodeImportRequest("9-9"))
        assertEquals(
            UsbIpWire.OpCommon(0x0111, UsbIpWire.OP_REP_IMPORT, UsbIpWire.ST_NODEV),
            UsbIpWire.decodeOpCommon(peer.read(8)),
        )
        assertEquals(-1, peer.input.read())
    }

    @Test
    fun `second import is refused until the first client leaves`() {
        val first = Peer().also { it.import() }
        val second = Peer()
        second.send(UsbIpWire.encodeImportRequest("1-5"))
        assertEquals(UsbIpWire.ST_DEV_BUSY, UsbIpWire.decodeOpCommon(second.read(8)).status)

        first.socket.close()
        assertTrue(disconnected.await(5, TimeUnit.SECONDS))
        assertEquals(0, connected.get())
        // The claim is released just after the callback.
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
        var status = UsbIpWire.ST_DEV_BUSY
        while (status == UsbIpWire.ST_DEV_BUSY && System.nanoTime() < deadline) {
            val retry = Peer()
            retry.send(UsbIpWire.encodeImportRequest("1-5"))
            status = UsbIpWire.decodeOpCommon(retry.read(8)).status
        }
        assertEquals(UsbIpWire.ST_OK, status)
    }

    @Test
    fun `silent connections of one computer are limited`() {
        val silent = List(6) { Peer() }
        val dropped = silent.count {
            it.socket.soTimeout = 200
            runCatching { it.input.read() }.getOrNull() == -1
        }
        assertEquals(2, dropped)
        silent[0].import()
        // An import no longer counts, so there is room for another one.
        Peer().send(UsbIpWire.encodeOpCommon(UsbIpWire.OP_REQ_DEVLIST))
    }

    @Test
    fun `unknown request gets an error reply`() {
        val peer = Peer()
        peer.send(UsbIpWire.encodeOpCommon(0x8099))
        assertEquals(
            UsbIpWire.OpCommon(0x0111, 0x0099, UsbIpWire.ST_NA),
            UsbIpWire.decodeOpCommon(peer.read(8)),
        )
    }

    @Test
    fun `idle interrupt does not block a control transfer`() {
        val peer = Peer().also { it.import() }
        peer.submit(seqnum = 1, ep = 1, direction = 1, length = 8)
        peer.submit(seqnum = 2, ep = 0, direction = 1, length = 4)
        backend.take(1)
        val control = backend.take(2)
        backend.finish(control, 0, byteArrayOf(1, 2, 3, 4))

        val reply = peer.reply()
        assertEquals(2, reply.seqnum)
        assertEquals(4, reply.actualLength)
        assertArrayEquals(byteArrayOf(1, 2, 3, 4), peer.read(4))
    }

    @Test
    fun `OUT data reaches the device and only the length comes back`() {
        val peer = Peer().also { it.import() }
        peer.submit(seqnum = 5, ep = 2, direction = 0, length = 3, data = byteArrayOf(7, 8, 9))
        val urb = backend.take(5)
        assertArrayEquals(byteArrayOf(7, 8, 9), urb.outData)
        backend.sink.complete(urb, 0, 3, null)
        assertEquals(Reply(UsbIpWire.RET_SUBMIT, 5, 0, 3), peer.reply())
        peer.assertNothingElse()
    }

    @Test
    fun `stall is reported without data`() {
        val peer = Peer().also { it.import() }
        peer.submit(seqnum = 6, ep = 0, direction = 1, length = 64)
        backend.finish(backend.take(6), UsbIpWire.EPIPE, ByteArray(0))
        assertEquals(Reply(UsbIpWire.RET_SUBMIT, 6, -32, 0), peer.reply())
        peer.assertNothingElse()
    }

    @Test
    fun `short read fails when the importer forbids it but still carries data`() {
        val peer = Peer().also { it.import() }
        peer.submit(seqnum = 7, ep = 1, direction = 1, length = 8, flags = 0x0001)
        backend.finish(backend.take(7), 0, byteArrayOf(1, 2))
        assertEquals(Reply(UsbIpWire.RET_SUBMIT, 7, UsbIpWire.EREMOTEIO, 2), peer.reply())
        assertArrayEquals(byteArrayOf(1, 2), peer.read(2))
    }

    @Test
    fun `unlinking a pending transfer cancels it and suppresses its reply`() {
        val peer = Peer().also { it.import() }
        peer.submit(seqnum = 10, ep = 1, direction = 1, length = 8)
        val urb = backend.take(10)
        peer.unlink(seqnum = 11, target = 10)

        assertEquals(Reply(UsbIpWire.RET_UNLINK, 11, -104, 0), peer.reply())
        assertTrue(backend.cancelled.contains(urb))
        backend.finish(urb, 0, byteArrayOf(1))
        peer.assertNothingElse()
    }

    @Test
    fun `unlinking a finished transfer reports success after its reply`() {
        val peer = Peer().also { it.import() }
        peer.submit(seqnum = 20, ep = 1, direction = 1, length = 1)
        backend.finish(backend.take(20), 0, byteArrayOf(9))
        peer.unlink(seqnum = 21, target = 20)

        assertEquals(Reply(UsbIpWire.RET_SUBMIT, 20, 0, 1), peer.reply())
        peer.read(1)
        assertEquals(Reply(UsbIpWire.RET_UNLINK, 21, 0, 0), peer.reply())
    }

    @Test
    fun `racing completion and unlink answer each transfer consistently`() {
        val peer = Peer().also { it.import() }
        val rounds = 2_000
        val completer = Thread {
            repeat(rounds) { backend.finish(backend.take(it * 2 + 1), 0, byteArrayOf(it.toByte())) }
        }.apply { start() }
        val writer = Thread {
            repeat(rounds) {
                peer.submit(seqnum = it * 2 + 1, ep = 1, direction = 1, length = 1)
                peer.unlink(seqnum = it * 2 + 2, target = it * 2 + 1)
            }
        }.apply { start() }

        val completed = HashSet<Int>()
        var unlinks = 0
        while (unlinks < rounds) {
            val reply = peer.reply()
            if (reply.command == UsbIpWire.RET_SUBMIT) {
                peer.read(1)
                assertTrue("answered twice", completed.add(reply.seqnum))
            } else {
                unlinks++
                val submitAnswered = reply.seqnum - 1 in completed
                assertEquals(if (submitAnswered) 0 else -104, reply.status)
            }
        }
        completer.join(5_000)
        writer.join(5_000)
        peer.assertNothingElse()
    }

    @Test
    fun `isochronous and oversized transfers are answered and the stream stays in sync`() {
        val peer = Peer().also { it.import() }
        peer.submit(seqnum = 30, ep = 3, direction = 0, length = 4, packets = 2, data = ByteArray(4 + 32))
        assertEquals(Reply(UsbIpWire.RET_SUBMIT, 30, UsbIpWire.EINVAL, 0), peer.reply())
        peer.submit(seqnum = 31, ep = 1, direction = 1, length = UrbSession.MAX_TRANSFER + 1)
        assertEquals(Reply(UsbIpWire.RET_SUBMIT, 31, UsbIpWire.EMSGSIZE, 0), peer.reply())
        peer.submit(seqnum = 32, ep = 1, direction = 1, length = 1, packets = -1)
        backend.finish(backend.take(32), 0, byteArrayOf(1))
        assertEquals(32, peer.reply().seqnum)
    }

    @Test
    fun `too many outstanding transfers are refused instead of blocking`() {
        val peer = Peer().also { it.import() }
        for (seq in 1..UrbSession.MAX_PENDING + 1) {
            peer.submit(seqnum = seq, ep = 1, direction = 1, length = 8)
        }
        assertEquals(
            Reply(UsbIpWire.RET_SUBMIT, UrbSession.MAX_PENDING + 1, UsbIpWire.ENOMEM, 0),
            peer.reply(),
        )
    }

    @Test
    fun `backend failure still produces an answer`() {
        val peer = Peer().also { it.import() }
        backend.failNext = true
        peer.submit(seqnum = 40, ep = 1, direction = 1, length = 8)
        assertEquals(Reply(UsbIpWire.RET_SUBMIT, 40, UsbIpWire.EPROTO, 0), peer.reply())
    }

    @Test
    fun `disconnect cancels everything in flight`() {
        val peer = Peer().also { it.import() }
        peer.submit(seqnum = 50, ep = 1, direction = 1, length = 8)
        val urb = backend.take(50)
        peer.socket.close()
        assertTrue(disconnected.await(5, TimeUnit.SECONDS))
        assertTrue(backend.cancelled.contains(urb))
        assertTrue(backend.ended.await(5, TimeUnit.SECONDS))
    }

    @Test
    fun `closing the listener disconnects the client`() {
        val peer = Peer().also { it.import() }
        // Wait for the session to be running, not just the import reply.
        peer.submit(seqnum = 60, ep = 1, direction = 1, length = 8)
        backend.take(60)
        listener.close()
        assertEquals(-1, runCatching { peer.input.read() }.getOrDefault(-1))
        assertTrue(disconnected.await(5, TimeUnit.SECONDS))
    }

    // ---- Helpers --------------------------------------------------------

    private data class Reply(
        val command: Int,
        val seqnum: Int,
        val status: Int,
        val actualLength: Int,
    )

    private inner class Peer {
        val socket = Socket(InetAddress.getLoopbackAddress(), port).apply {
            tcpNoDelay = true
            soTimeout = 5_000
        }
        val input = DataInputStream(socket.getInputStream())

        fun send(bytes: ByteArray) = socket.getOutputStream().write(bytes)

        fun read(size: Int) = ByteArray(size).also { input.readFully(it) }

        fun import() {
            send(UsbIpWire.encodeImportRequest("1-5"))
            assertEquals(UsbIpWire.ST_OK, UsbIpWire.decodeOpCommon(read(8)).status)
            assertEquals(record, UsbIpWire.decodeDeviceRecord(read(312)))
        }

        fun submit(
            seqnum: Int,
            ep: Int,
            direction: Int,
            length: Int,
            flags: Int = 0,
            packets: Int = 0,
            data: ByteArray = ByteArray(0),
        ) {
            val buf = ByteBuffer.allocate(48 + data.size)
            for (field in listOf(1, seqnum, 0x00010005, direction, ep, flags, length, 0, packets, 0)) {
                buf.putInt(field)
            }
            buf.position(48)
            buf.put(data)
            send(buf.array())
        }

        fun unlink(seqnum: Int, target: Int) {
            val buf = ByteBuffer.allocate(48)
            for (field in listOf(2, seqnum, 0x00010005, 0, 0, target)) buf.putInt(field)
            send(buf.array())
        }

        fun reply(): Reply {
            val buf = ByteBuffer.wrap(read(48))
            val command = buf.getInt(0)
            assertEquals("devid, direction and ep must be 0", 0, buf.getInt(8) or buf.getInt(12) or buf.getInt(16))
            return Reply(command, buf.getInt(4), buf.getInt(20), if (command == 3) buf.getInt(24) else 0)
        }

        fun assertNothingElse() {
            Thread.sleep(50)
            assertEquals(0, input.available())
        }
    }

    private class FakeBackend : UrbBackend {
        @Volatile
        lateinit var sink: UrbSink

        @Volatile
        var failNext = false
        val cancelled: MutableSet<Urb> = java.util.concurrent.ConcurrentHashMap.newKeySet()
        val ended = CountDownLatch(1)
        private val submitted = LinkedBlockingQueue<Urb>()

        override fun begin(sink: UrbSink) {
            this.sink = sink
        }

        override fun submit(urb: Urb) {
            if (failNext) {
                failNext = false
                throw IllegalStateException("simulated failure")
            }
            submitted.add(urb)
        }

        override fun cancel(urb: Urb) {
            cancelled.add(urb)
        }

        override fun end() = ended.countDown()

        fun take(seqnum: Int): Urb {
            val urb = submitted.poll(5, TimeUnit.SECONDS) ?: error("nothing was submitted")
            assertEquals(seqnum, urb.command.seqnum)
            return urb
        }

        fun finish(urb: Urb, status: Int, data: ByteArray) =
            sink.complete(urb, status, data.size, ByteBuffer.wrap(data))
    }
}
