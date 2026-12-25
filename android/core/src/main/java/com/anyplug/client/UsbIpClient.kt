package com.anyplug.client

import com.anyplug.pairing.PairingStore
import com.anyplug.pairing.PublicKey
import com.anyplug.protocol.UsbIpWire
import java.io.IOException

/**
 * Uses a USB device shared by another machine, on rooted devices only.
 *
 * All the work happens in [VhciAttachMain], which runs as root and hands the
 * connection to the kernel. This class starts that helper, relays its answer
 * and keeps it alive. Without root and the vhci_hcd driver the attempt fails;
 * there is no fallback, see [ClientSupport].
 *
 * @param pairings has our key and the paired servers
 * @param apkPath path of the installed APK, which holds the helper's code
 */
class UsbIpClient(
    private val apkPath: String,
    private val serverHost: String,
    private val serverPort: Int = UsbIpWire.DEFAULT_PORT,
    private val busId: String,
    private val pairings: PairingStore,
    private val onServerProven: (PublicKey) -> Unit = {},
) {
    private val lock = Any()
    private var process: Process? = null
    private var stopped = false

    /**
     * Attach the device and block until [stop].
     *
     * @param onAttached called once the kernel has accepted the device
     * @throws IOException if the device could not be attached, or was lost
     */
    fun run(onAttached: () -> Unit) {
        val request =
            HelperRequest(serverHost, serverPort, busId, pairings.identity, pairings.servers)
        if (listOf(serverHost, busId).any { it.isBlank() || '\n' in it || '\r' in it }) {
            throw IOException("Enter a server address and a bus ID.")
        }
        if (busId.toByteArray().size >= UsbIpWire.BUSID_SIZE) {
            throw IOException("The bus ID is too long.")
        }
        val helper = startHelper() ?: return
        try {
            helper.outputStream.write(request.encode().toByteArray())
            helper.outputStream.flush()
            relay(helper, onAttached)
        } catch (e: IOException) {
            // Closing the streams from stop() ends up here as well.
            if (!isStopped()) throw e
        } finally {
            closeInput(helper)
        }
    }

    /** Detach the device. The helper notices that its input has closed. */
    fun stop() {
        val helper = synchronized(lock) {
            stopped = true
            process
        }
        helper?.let { closeInput(it) }
    }

    private fun relay(helper: Process, onAttached: () -> Unit) {
        var attached = false
        var lastOutput = ""
        helper.inputStream.bufferedReader().forEachLine { line ->
            when {
                line == VhciAttachMain.REPLY_ATTACHED -> {
                    attached = true
                    if (!isStopped()) onAttached()
                }
                line.startsWith(VhciAttachMain.REPLY_SERVER) ->
                    PublicKey.fromHex(line.removePrefix(VhciAttachMain.REPLY_SERVER))
                        ?.let(onServerProven)
                line == VhciAttachMain.REPLY_GONE ->
                    throw IOException("The connection to $serverHost was lost.")
                line.startsWith(VhciAttachMain.REPLY_ERROR) ->
                    throw IOException(line.removePrefix(VhciAttachMain.REPLY_ERROR))
                line.isNotBlank() -> lastOutput = line
            }
        }
        if (isStopped()) return
        throw IOException(
            when {
                attached -> "The connection to $serverHost was lost."
                lastOutput.isEmpty() -> "AnyPlug was not given root access."
                else -> "AnyPlug could not run as root: $lastOutput"
            },
        )
    }

    /** Null if [stop] came first. */
    private fun startHelper(): Process? {
        // Only the APK path reaches the root shell. Everything the user or the
        // network supplied goes through standard input.
        require('\'' !in apkPath) { "unexpected APK path" }
        val command = "CLASSPATH='$apkPath' exec app_process /system/bin " +
            VhciAttachMain::class.java.name
        synchronized(lock) {
            if (stopped) return null
            return try {
                ProcessBuilder("su", "-c", command).redirectErrorStream(true).start()
            } catch (e: IOException) {
                throw IOException("This device is not rooted, so it cannot use remote USB devices.", e)
            }.also { process = it }
        }
    }

    private fun isStopped(): Boolean = synchronized(lock) { stopped }

    private fun closeInput(helper: Process) {
        runCatching { helper.outputStream.close() }
    }
}
