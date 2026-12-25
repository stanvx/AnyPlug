package com.anyplug.server

import android.content.Context
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.Process
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.anyplug.WakeLockManager
import com.anyplug.pairing.ClientAccess
import com.anyplug.protocol.UsbIpWire
import com.anyplug.usbManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.IOException
import java.net.Socket

/**
 * Exports one locally attached USB device over USB/IP, so that
 * `usbip attach` on Linux or usbip-win2 on Windows can import it.
 *
 * An instance shares once: [start] runs until [stop] is called, the device
 * is unplugged, or an error occurs.
 */
class UsbIpServer(
    private val context: Context,
    private val deviceFilter: UsbDeviceFilter,
    private val access: ClientAccess,
    private val wakeLockManager: WakeLockManager? = null,
    private val port: Int = DEFAULT_PORT,
) {
    data class UsbDeviceFilter(val vendorId: Int, val productId: Int)

    private val lock = Any()
    private var stopped = false
    private var listener: UsbIpListener? = null

    /**
     * Claim the device and serve clients. Suspends for as long as the device
     * is shared and returns normally after [stop] or an unplug.
     *
     * @param onSharing called once clients can connect, with the bus ID they need
     */
    suspend fun start(onSharing: (busId: String) -> Unit = {}) = withContext(Dispatchers.IO) {
        val usbManager = context.usbManager
        val device = findDevice(usbManager)
        val backend = openBackend(usbManager, device)
        try {
            val listener = UsbIpListener(port, backend, backend::describe, access, hooks())
            val live = synchronized(lock) {
                if (!stopped) this@UsbIpServer.listener = listener
                !stopped
            }
            if (live) {
                listener.bind()
                onSharing(backend.describe().record.busId)
                listener.serve()
            }
        } finally {
            backend.close()
        }
    }

    /** Disconnect clients and stop sharing. Returns immediately; [start] does the cleanup. */
    fun stop() {
        val current = synchronized(lock) {
            stopped = true
            listener
        }
        current?.close()
    }

    /** Disconnect everybody whom [access] does not allow any more. */
    fun endDisallowed() {
        synchronized(lock) { listener }?.endDisallowed()
    }

    private fun findDevice(manager: UsbManager): UsbDevice =
        manager.deviceList.values.firstOrNull {
            it.vendorId == deviceFilter.vendorId && it.productId == deviceFilter.productId
        } ?: throw IOException("USB device ${filterText()} is no longer connected.")

    private fun openBackend(manager: UsbManager, device: UsbDevice): AndroidUsbBackend {
        if (!manager.hasPermission(device)) {
            throw IOException("Allow AnyPlug to use this USB device, then share it again.")
        }
        val connection = manager.openDevice(device)
            ?: throw IOException("Android could not open USB device ${filterText()}.")
        return AndroidUsbBackend.open(
            device = device,
            connection = connection,
            isAttached = { manager.deviceList.containsKey(device.deviceName) },
            onDeviceLost = ::stop,
            onTransferThread = ::raisePriority,
        )
    }

    private fun filterText(): String =
        "%04x:%04x".format(deviceFilter.vendorId, deviceFilter.productId)

    private fun hooks() = UsbIpListener.Hooks(
        onClientConnected = { wakeLockManager?.acquireTransferWakeLock() },
        onClientDisconnected = { wakeLockManager?.releaseTransferWakeLock() },
        onTransferThread = ::raisePriority,
        configureSocket = ::detectDeadPeers,
        log = { Log.i(TAG, it) },
    )

    /** These threads only shuttle small messages, so they are safe to run ahead of the UI. */
    private fun raisePriority() {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        } catch (e: SecurityException) {
            Log.w(TAG, "could not raise thread priority", e)
        }
    }

    /**
     * Notice a client that vanished without closing the connection, for
     * example by leaving Wi-Fi range, within about 25 seconds. Until then the
     * device counts as busy and nobody can import it again. On Android 9 and
     * older only the default keepalive applies, which takes about two hours;
     * sharing the device again clears it sooner.
     */
    private fun detectDeadPeers(socket: Socket) {
        try {
            socket.keepAlive = true
            // Before Android 10 the descriptor below is the socket's own rather
            // than a duplicate, and closing it would close the connection.
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
            ParcelFileDescriptor.fromSocket(socket).use { pfd ->
                val fd = pfd.fileDescriptor
                Os.setsockoptInt(fd, OsConstants.IPPROTO_TCP, TCP_KEEPIDLE, 10)
                Os.setsockoptInt(fd, OsConstants.IPPROTO_TCP, TCP_KEEPINTVL, 5)
                Os.setsockoptInt(fd, OsConstants.IPPROTO_TCP, TCP_KEEPCNT, 3)
                Os.setsockoptInt(fd, OsConstants.IPPROTO_TCP, TCP_USER_TIMEOUT, 25_000)
            }
        } catch (e: Exception) {
            // Only slows down recovery from a dead peer.
            Log.w(TAG, "could not tune keepalive", e)
        }
    }

    companion object {
        const val DEFAULT_PORT = UsbIpWire.DEFAULT_PORT
        private const val TAG = "UsbIpServer"

        // Values from linux/tcp.h, which OsConstants does not cover.
        private const val TCP_KEEPIDLE = 4
        private const val TCP_KEEPINTVL = 5
        private const val TCP_KEEPCNT = 6
        private const val TCP_USER_TIMEOUT = 18
    }
}
