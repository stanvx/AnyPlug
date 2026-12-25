package com.anyplug.pairing

import com.anyplug.client.ServerLink
import com.anyplug.client.importRemoteDevice
import com.anyplug.client.serverAddress
import com.anyplug.protocol.UsbIpWire
import com.anyplug.server.UrbBackend
import com.anyplug.server.UsbIpListener
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.io.IOException
import java.lang.reflect.Proxy
import java.net.ServerSocket
import java.nio.ByteBuffer
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * Against the real desktop programs over loopback. Skipped unless
 * `ANYPLUG_BIN` names the directory with `usbip-server` and `usbip-client`.
 */
class RustInteropTest {
    @get:Rule
    val folder = TemporaryFolder()

    private val programs = System.getenv("ANYPLUG_BIN")

    @Before
    fun setUp() = assumeTrue(programs != null)

    @Test
    fun `desktop client pairs with this server and uses it encrypted`() {
        val store = PairingStore(folder.newFolder("phone"))
        val window = PairingWindow()
        val record = UsbIpWire.DeviceRecord(
            "/sys/bus/usb/devices/1-5", "1-5", 1, 5, 3, 0x1234, 0x5678, 0x0100, 0, 0, 0, 1, 1, 1,
        )
        val listener = UsbIpListener(
            port = 0,
            backend = NoTransfers,
            describe = {
                UsbIpWire.ExportedDevice(record, listOf(UsbIpWire.InterfaceRecord(3, 0, 0)))
            },
            access = PairedAccess(store, window, "phone", allowUnpaired = { false }),
            hooks = UsbIpListener.Hooks(onClientConnected = {}, onClientDisconnected = {}),
        )
        val server = "127.0.0.1:${listener.bind()}"
        val serving = thread { listener.serve() }
        try {
            assertFalse(client("list", server).succeeded)

            val code = window.open()
            assertFalse(client("pair", server, "AAAA-AAAA-AAAA").succeeded)
            assertTrue(store.clients.isEmpty())
            val paired = client("pair", server, code.text, "--name", "desk")
            assertTrue(paired.output, paired.succeeded)
            assertEquals(listOf("desk"), store.clients.map { it.name })
            assertFalse("a code works once", window.isOpen)

            val listed = client("list", server)
            assertTrue(listed.output, listed.succeeded && "1234:5678" in listed.output)

            store.removeClient(store.clients.single().key)
            assertFalse(client("list", server).succeeded)
        } finally {
            listener.close()
            serving.join()
        }
    }

    @Test
    fun `this client pairs with the desktop server and reads a descriptor`() {
        val port = ServerSocket(0).use { it.localPort }
        val script = folder.newFile("script").apply { writeText("wait 60000\n") }
        val server = start(
            "usbip-server", "-b", "127.0.0.1", "-p", "$port", "--virtual-gamepad", script.path,
        )
        try {
            val store = PairingStore(folder.newFolder("tablet"))
            val identity = store.identity
            fun open() = ServerLink.open("127.0.0.1", port, identity, store.servers)
            waitUntil { runCatching { open().close() }.isSuccess }

            val refusal = assertThrows(IOException::class.java) { open().use { it.listDevices() } }
            assertEquals(ServerLink.PAIR_FIRST, refusal.message)

            // It keeps running until the code is used.
            val showing = start("usbip-server", "pair")
            val code = showing.inputStream.bufferedReader().lineSequence()
                .firstNotNullOf { Regex("[0-9A-Z]{4}(-[0-9A-Z]{4}){2}").find(it) }
                .let { PairingCode.parse(it.value) }
            val peer = ServerLink.pair("127.0.0.1", port, identity, code!!, "tablet")
            assertTrue(showing.waitFor(10, TimeUnit.SECONDS))
            store.addServer(peer.key, peer.name, serverAddress("127.0.0.1", port))

            open().use { assertEquals(listOf("1-1"), it.listDevices().map { d -> d.busId }) }
            open().use { link ->
                assertNotNull(link.server)
                importRemoteDevice(link.input, link.output, "1-1")
                val descriptor = readDeviceDescriptor(link)
                assertEquals(listOf<Byte>(18, 1), descriptor.take(2))
            }

            assertTrue(run("usbip-server", "revoke", "tablet").succeeded)
            // Refused, and not quietly used without protection.
            assertThrows(SessionRefused::class.java) { open() }
        } finally {
            server.destroy()
            server.waitFor(5, TimeUnit.SECONDS)
        }
    }

    private fun readDeviceDescriptor(link: ServerLink): ByteArray {
        val request = ByteBuffer.allocate(48)
        for (field in listOf(1, 1, 0x00010001, 1, 0, 0, 18, 0, 0, 0)) request.putInt(field)
        request.put(byteArrayOf(0x80.toByte(), 6, 0, 1, 0, 0, 18, 0))
        link.output.write(request.array())
        link.output.flush()
        val reply = ByteBuffer.wrap(UsbIpWire.readExactly(link.input, 48))
        assertEquals(listOf(3, 1), listOf(reply.getInt(0), reply.getInt(4)))
        assertEquals(listOf(0, 18), listOf(reply.getInt(20), reply.getInt(24)))
        return UsbIpWire.readExactly(link.input, 18)
    }

    private class Result(val succeeded: Boolean, val output: String)

    private fun client(vararg arguments: String) = run("usbip-client", *arguments)

    private fun run(program: String, vararg arguments: String): Result {
        val process = start(program, *arguments)
        process.outputStream.close()
        val output = process.inputStream.bufferedReader().readText()
        return Result(process.waitFor() == 0, output)
    }

    private fun start(program: String, vararg arguments: String): Process {
        val log = if ("-p" in arguments) File(folder.root, "server.log") else null
        return ProcessBuilder(File(programs, program).path, *arguments)
            .redirectErrorStream(true)
            .apply {
                environment()["ANYPLUG_STATE_DIR"] = File(folder.root, program).path
                log?.let { redirectOutput(it) }
            }
            .start()
    }

    private fun waitUntil(condition: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while (!condition()) {
            assertTrue("timed out", System.nanoTime() < deadline)
            Thread.sleep(50)
        }
    }

    private companion object {
        /** The desktop client only lists here, because an import needs a kernel driver. */
        val NoTransfers = Proxy.newProxyInstance(
            UrbBackend::class.java.classLoader,
            arrayOf(UrbBackend::class.java),
        ) { _, method, _ -> error("unexpected ${method.name}") } as UrbBackend
    }
}
