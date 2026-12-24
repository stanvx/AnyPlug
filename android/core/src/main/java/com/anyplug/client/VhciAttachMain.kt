package com.anyplug.client

import android.os.ParcelFileDescriptor
import java.io.BufferedReader
import java.io.File
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * Attaches a remote USB device to the kernel's vhci_hcd driver.
 *
 * This is not part of the app process. [UsbIpClient] starts it as root with
 * `app_process`, because the `attach` file takes a socket descriptor of the
 * process that writes it: whoever writes must be root and must own the
 * connection to the server.
 *
 * It reads host, port and bus ID from standard input, one per line, reports
 * with the `REPLY_` prefixes below on standard output, and then stays alive.
 * When standard input closes, because the user stopped or the app died, it
 * detaches the device.
 */
object VhciAttachMain {
    const val REPLY_ATTACHED = "anyplug-attached"
    const val REPLY_ERROR = "anyplug-error "
    const val REPLY_GONE = "anyplug-gone"

    private val controller = File("/sys/devices/platform/vhci_hcd.0")
    private const val TIMEOUT_MS = 5_000

    @JvmStatic
    fun main(args: Array<String>) {
        val exitCode = try {
            run(System.`in`.bufferedReader())
            0
        } catch (e: Exception) {
            val reason = e.message ?: e.javaClass.simpleName
            println(REPLY_ERROR + reason.replace('\n', ' '))
            1
        }
        System.out.flush()
        Runtime.getRuntime().halt(exitCode)
    }

    private fun run(input: BufferedReader) {
        val host = input.readLine() ?: throw IOException("no server given")
        val port = input.readLine()?.toIntOrNull() ?: throw IOException("no port given")
        val busId = input.readLine() ?: throw IOException("no bus ID given")

        requireDriver()
        val socket = connect(host, port)
        val record = importRemoteDevice(socket.getInputStream(), socket.getOutputStream(), busId)
        // The kernel inherits the receive timeout, and an idle device is silent.
        socket.soTimeout = 0

        // Neither `socket` nor `descriptor` is ever closed here: on Android 9
        // and older they share one descriptor. The process exit releases them.
        val descriptor = ParcelFileDescriptor.fromSocket(socket)
        val vhciPort = attach(descriptor.fd, record.devId, record.speed)
        println(REPLY_ATTACHED)
        System.out.flush()

        val stopRequested = CountDownLatch(1)
        thread(isDaemon = true) {
            runCatching { while (input.readLine() != null) Unit }
            stopRequested.countDown()
        }
        while (!stopRequested.await(1, TimeUnit.SECONDS)) {
            if (readPorts().firstOrNull { it.number == vhciPort }?.isFree == true) {
                println(REPLY_GONE)
                return
            }
        }
        File(controller, "detach").writeText("$vhciPort\n")
    }

    private fun requireDriver() {
        if (controller.exists()) return
        runCatching { ProcessBuilder("modprobe", "vhci-hcd").start().waitFor() }
        if (!controller.exists()) {
            throw IOException(
                "This device's kernel has no vhci_hcd driver, so it cannot use remote USB devices.",
            )
        }
    }

    private fun connect(host: String, port: Int): Socket = try {
        Socket().apply {
            tcpNoDelay = true
            keepAlive = true
            soTimeout = TIMEOUT_MS
            connect(InetSocketAddress(host, port), TIMEOUT_MS)
        }
    } catch (e: IOException) {
        throw IOException("Could not reach $host on port $port.", e)
    }

    private fun attach(fd: Int, devId: Int, speed: Int): Int {
        var failure: IOException? = null
        for (port in freeVhciPorts(readPorts(), speed)) {
            try {
                File(controller, "attach").writeText("${port.number} $fd $devId $speed\n")
                return port.number
            } catch (e: IOException) {
                // Someone else may have taken the port in the meantime.
                failure = e
            }
        }
        throw failure?.let { IOException("The kernel refused the device: ${it.message}", it) }
            ?: IOException("All virtual USB ports are in use.")
    }

    /** Extra controllers publish `status.1`, `status.2` and so on in the same directory. */
    private fun readPorts(): List<VhciPort> =
        controller.listFiles { file -> file.name.startsWith("status") }
            .orEmpty()
            .sortedBy { it.name }
            .flatMap { parseVhciStatus(it.readText()) }
}
