package com.anyplug.client

import android.os.ParcelFileDescriptor
import android.os.Process
import android.system.Os
import android.system.OsConstants
import java.io.BufferedReader
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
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
 * It reads a [HelperRequest] from standard input, reports
 * with the `REPLY_` prefixes below on standard output, and then stays alive.
 * When standard input closes, because the user stopped or the app died, it
 * detaches the device.
 *
 * The kernel cannot decrypt. With a paired server it gets one end of a socket
 * pair instead of the connection, and two threads here relay between the other
 * end and the server.
 */
object VhciAttachMain {
    const val REPLY_ATTACHED = "anyplug-attached"
    const val REPLY_ERROR = "anyplug-error "
    const val REPLY_SERVER = "anyplug-server "
    const val REPLY_GONE = "anyplug-gone"

    private val controller = File("/sys/devices/platform/vhci_hcd.0")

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
        val request = HelperRequest.read(input)
        requireDriver()
        val link = ServerLink.open(request.host, request.port, request.identity, request.servers)
        val record = importRemoteDevice(link.input, link.output, request.busId)
        // An idle device is silent. The kernel inherits the timeout as well.
        link.socket.soTimeout = 0

        // None of the descriptors is closed here: on Android 9 and older, `link`
        // and its descriptor share one. The process exit releases them.
        val vhciPort = if (link.server == null) {
            attach(ParcelFileDescriptor.fromSocket(link.socket).fd, record.devId, record.speed)
        } else {
            println(REPLY_SERVER + link.server.toHex())
            attachRelayed(link, record.devId, record.speed)
        }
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

    /** Give the kernel one end of a socket pair, and relay to the other one. */
    private fun attachRelayed(link: ServerLink, devId: Int, speed: Int): Int {
        val (kernel, ours) = ParcelFileDescriptor.createSocketPair()
        val port = attach(kernel.fd, devId, speed)
        // The kernel holds its own reference. Ours would keep the pair open.
        kernel.close()
        val fromKernel = FileInputStream(ours.fileDescriptor)
        val toKernel = FileOutputStream(ours.fileDescriptor)
        val directions = listOf(
            { relay(link.input, toKernel) },
            { relay(fromKernel, link.output) },
        )
        for (direction in directions) {
            thread(name = "relay", isDaemon = true) {
                Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
                runCatching(direction)
                // Whichever side ended, end the other one too. The kernel then
                // frees the port, which the loop in `run` notices.
                runCatching { link.close() }
                runCatching { Os.shutdown(ours.fileDescriptor, OsConstants.SHUT_RDWR) }
            }
        }
        return port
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
