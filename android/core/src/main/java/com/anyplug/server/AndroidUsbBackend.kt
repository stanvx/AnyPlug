package com.anyplug.server

import android.hardware.usb.UsbConfiguration
import android.hardware.usb.UsbConstants
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbDeviceConnection
import android.hardware.usb.UsbEndpoint
import android.hardware.usb.UsbInterface
import android.hardware.usb.UsbRequest
import android.os.SystemClock
import android.util.Log
import com.anyplug.protocol.RawDescriptors
import com.anyplug.protocol.UsbAddress
import com.anyplug.protocol.UsbIpWire
import com.anyplug.protocol.guessSpeed
import com.anyplug.protocol.speedFromSysfs
import com.anyplug.protocol.window
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import java.util.ArrayDeque
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeoutException

/**
 * Runs URBs against a real device through the Android USB Host API.
 *
 * Bulk and interrupt transfers are queued with [UsbRequest] and collected by
 * one reaper thread, so any number can be outstanding. Control transfers have
 * no asynchronous API and run one at a time on a separate worker.
 *
 * Limits imposed by the public API, none of which the app can work around:
 * - A finished [UsbRequest] does not say why it finished. A stall is detected
 *   by asking the device for its endpoint status whenever a transfer moves
 *   less data than a success would explain; other errors look like a short
 *   transfer.
 * - There is no equivalent of `usb_clear_halt`, so CLEAR_FEATURE(HALT) goes to
 *   the device as an ordinary control transfer and the host controller's data
 *   toggle is left to the phone's kernel.
 * - A control transfer in progress cannot be cancelled.
 * - Isochronous endpoints are not supported.
 */
internal class AndroidUsbBackend private constructor(
    private val device: UsbDevice,
    private val connection: UsbDeviceConnection,
    private val address: UsbAddress,
    private val isAttached: () -> Boolean,
    private val onDeviceLost: () -> Unit,
    private val onTransferThread: () -> Unit,
) : UrbBackend {

    /** A reusable request and the direct buffer it transfers from or into. */
    private class Slot(val endpoint: UsbEndpoint, val request: UsbRequest) {
        var buffer: ByteBuffer = ByteBuffer.allocateDirect(0)

        /** The transfer this slot carries, or null for a trailing zero-length packet. */
        var urb: Urb? = null
        var queued = false
    }

    private val raw = RawDescriptors(connection.rawDescriptors)

    @Volatile
    private var sink: UrbSink = UrbSink { _, _, _, _ -> }

    @Volatile
    private var configuration: UsbConfiguration = readActiveConfiguration()

    /** Interface id to its selected alternate setting. Only the control worker writes it. */
    private val alternates = HashMap<Int, UsbInterface>()

    /** Active endpoints, indexed by [endpointIndex]. */
    @Volatile
    private var endpoints: Array<UsbEndpoint?> = arrayOfNulls(32)

    private val speed: Int by lazy { detectSpeed() }

    private val controlQueue = LinkedBlockingQueue<() -> Unit>()

    /** Transfers per endpoint whose outcome the control worker is still settling. */
    private val unsettled = IntArray(32)

    // `gate` guards inFlight, sessionActive, closing, unsettled and the slot pool.
    @Suppress("PLATFORM_CLASS_MAPPED_TO_KOTLIN")
    private val gate = Object()
    private val inFlight = HashSet<Slot>()
    private var sessionActive = false
    private var closing = false
    private val pool = Array(32) { ArrayDeque<Slot>() }

    private val reaper = Thread({ reapLoop() }, "usbip-reaper")
    private val controlWorker = Thread({ controlLoop() }, "usbip-control")

    // ---- Lifecycle ------------------------------------------------------

    private fun open() {
        claimInterfaces()
        // Settle this now; the first client should not wait for the probe.
        Log.i(TAG, "sharing ${address.busId}, speed code $speed")
        reaper.start()
        controlWorker.start()
    }

    /** Release the device. No session may be running. */
    fun close() {
        synchronized(gate) {
            closing = true
            gate.notifyAll()
        }
        cancelAll()
        controlQueue.add(STOP)
        // The connection must outlive both threads: closing it under a
        // blocked requestWait() crashes in native code on some releases.
        reaper.join(CLOSE_JOIN_MS)
        controlWorker.join(CONTROL_TIMEOUT_MS + CLOSE_JOIN_MS)
        if (reaper.isAlive || controlWorker.isAlive) {
            Log.e(TAG, "USB threads did not stop, leaving the connection open")
            return
        }
        synchronized(gate) {
            pool.forEach { slots -> slots.forEach { it.request.close() } }
            pool.forEach { it.clear() }
        }
        alternates.values.forEach { connection.releaseInterface(it) }
        connection.close()
    }

    override fun begin(sink: UrbSink) {
        this.sink = sink
        synchronized(gate) {
            sessionActive = true
            gate.notifyAll()
        }
    }

    override fun end() {
        cancelAll()
        awaitIdle(DRAIN_MS)
        synchronized(gate) { sessionActive = false }
    }

    private fun cancelAll() {
        val slots = synchronized(gate) { inFlight.toList() }
        for (slot in slots) {
            synchronized(slot) { if (slot.queued) slot.request.cancel() }
        }
    }

    private fun awaitIdle(timeoutMs: Long): Boolean {
        val deadline = SystemClock.elapsedRealtime() + timeoutMs
        synchronized(gate) {
            while (inFlight.isNotEmpty()) {
                val left = deadline - SystemClock.elapsedRealtime()
                if (left <= 0) return false
                gate.wait(left)
            }
        }
        return true
    }

    // ---- Description ----------------------------------------------------

    fun describe(): UsbIpWire.ExportedDevice {
        val config = configuration
        // Android lists every alternate setting as its own UsbInterface.
        val interfaces = interfacesById(config).values.map {
            UsbIpWire.InterfaceRecord(
                it.interfaceClass,
                it.interfaceSubclass,
                it.interfaceProtocol,
            )
        }
        return UsbIpWire.ExportedDevice(
            record = UsbIpWire.DeviceRecord(
                path = "/sys/bus/usb/devices/${address.busId}",
                busId = address.busId,
                busNum = address.busNum,
                devNum = address.devNum,
                speed = speed,
                vendorId = device.vendorId,
                productId = device.productId,
                bcdDevice = raw.bcdDevice ?: 0,
                deviceClass = device.deviceClass,
                deviceSubclass = device.deviceSubclass,
                deviceProtocol = device.deviceProtocol,
                configurationValue = config.id,
                numConfigurations = device.configurationCount,
                numInterfaces = interfaces.size,
            ),
            interfaces = interfaces,
        )
    }

    /** First setting of each interface in [config], preferring alternate setting 0. */
    private fun interfacesById(config: UsbConfiguration): Map<Int, UsbInterface> {
        val byId = LinkedHashMap<Int, UsbInterface>()
        for (i in 0 until config.interfaceCount) {
            val iface = config.getInterface(i)
            val known = byId[iface.id]
            if (known == null || iface.alternateSetting < known.alternateSetting) {
                byId[iface.id] = iface
            }
        }
        return byId
    }

    private fun readActiveConfiguration(): UsbConfiguration {
        val value = ByteArray(1)
        val read = connection.controlTransfer(
            UsbConstants.USB_DIR_IN, REQ_GET_CONFIGURATION, 0, 0, value, 1, PROBE_TIMEOUT_MS,
        )
        val active = if (read == 1) findConfiguration(value[0].toInt() and 0xFF) else null
        return active ?: device.getConfiguration(0)
    }

    private fun findConfiguration(value: Int): UsbConfiguration? =
        (0 until device.configurationCount)
            .map { device.getConfiguration(it) }
            .firstOrNull { it.id == value }

    private fun detectSpeed(): Int {
        sysfsSpeed()?.let { return it }
        val qualifier = ByteArray(10)
        val read = connection.controlTransfer(
            UsbConstants.USB_DIR_IN,
            REQ_GET_DESCRIPTOR,
            DESC_DEVICE_QUALIFIER shl 8,
            0,
            qualifier,
            qualifier.size,
            PROBE_TIMEOUT_MS,
        )
        val answered = read == qualifier.size && qualifier[1].toInt() == DESC_DEVICE_QUALIFIER
        return guessSpeed(raw, answered)
    }

    /** Readable on a few devices only; SELinux normally denies it. */
    private fun sysfsSpeed(): Int? = runCatching {
        val dir = File("/sys/bus/usb/devices").listFiles().orEmpty().firstOrNull {
            File(it, "busnum").readText().trim().toInt() == address.busNum &&
                File(it, "devnum").readText().trim().toInt() == address.devNum
        }
        dir?.let { speedFromSysfs(File(it, "speed").readText()) }
    }.getOrNull()

    // ---- Interfaces -----------------------------------------------------

    /**
     * Claim every interface of the active configuration, detaching kernel
     * drivers. Claiming is per interface id, not per alternate setting.
     */
    private fun claimInterfaces() {
        for ((id, iface) in interfacesById(configuration)) {
            if (!connection.claimInterface(iface, true)) {
                throw IOException(
                    "Android would not release interface $id of this device. If it is a " +
                        "storage device, eject it in Android Settings first.",
                )
            }
            alternates[id] = iface
        }
        refreshEndpoints()
    }

    private fun refreshEndpoints() {
        val table = arrayOfNulls<UsbEndpoint>(32)
        for (iface in alternates.values) {
            for (i in 0 until iface.endpointCount) {
                val endpoint = iface.getEndpoint(i)
                val isIn = endpoint.direction == UsbConstants.USB_DIR_IN
                table[endpointIndex(endpoint.endpointNumber, isIn)] = endpoint
            }
        }
        endpoints = table
    }

    // ---- Submission -----------------------------------------------------

    override fun submit(urb: Urb) {
        if (urb.endpoint == 0) {
            controlQueue.add { runControl(urb) }
            return
        }
        val index = endpointIndex(urb.endpoint, urb.isIn)
        val endpoint = endpoints[index]
        if (endpoint == null) {
            sink.complete(urb, UsbIpWire.ESHUTDOWN, 0, null)
            return
        }
        if (endpoint.type == UsbConstants.USB_ENDPOINT_XFER_ISOC) {
            sink.complete(urb, UsbIpWire.EINVAL, 0, null)
            return
        }
        val slot = takeSlot(index, endpoint, urb.length)
        if (slot == null) {
            sink.complete(urb, UsbIpWire.ENOMEM, 0, null)
            return
        }
        slot.buffer.window(0, urb.length)
        if (!urb.isIn) {
            slot.buffer.put(urb.outData)
            slot.buffer.window(0, urb.length)
        }
        if (!queue(slot, urb)) {
            // The API gives no reason. Out of usbfs memory is the likely one
            // while the device is still there.
            val gone = !isAttached()
            sink.complete(urb, if (gone) UsbIpWire.ESHUTDOWN else UsbIpWire.ENOMEM, 0, null)
            if (gone) onDeviceLost()
            return
        }
        if (needsZeroPacket(urb, endpoint)) queueZeroPacket(index, endpoint)
    }

    private fun needsZeroPacket(urb: Urb, endpoint: UsbEndpoint): Boolean =
        !urb.isIn &&
            urb.transferFlags and UsbIpWire.URB_ZERO_PACKET != 0 &&
            endpoint.type == UsbConstants.USB_ENDPOINT_XFER_BULK &&
            urb.length > 0 &&
            endpoint.maxPacketSize > 0 &&
            urb.length % endpoint.maxPacketSize == 0

    /** UsbRequest cannot ask for a terminating empty packet, so send one explicitly. */
    private fun queueZeroPacket(index: Int, endpoint: UsbEndpoint) {
        val slot = takeSlot(index, endpoint, 0) ?: return
        slot.buffer.window(0, 0)
        queue(slot, null)
    }

    private fun queue(slot: Slot, urb: Urb?): Boolean {
        val ok = synchronized(slot) {
            slot.urb = urb
            urb?.backendState = slot
            synchronized(gate) { inFlight.add(slot) }
            slot.queued = true
            slot.request.queue(slot.buffer).also { if (!it) slot.queued = false }
        }
        if (!ok) retire(slot)
        return ok
    }

    override fun cancel(urb: Urb) {
        // Control transfers have no slot; their result is dropped by the session.
        val slot = urb.backendState as? Slot ?: return
        // The slot may already carry a later transfer, which must survive.
        synchronized(slot) {
            if (slot.queued && slot.urb === urb) slot.request.cancel()
        }
    }

    // ---- Slot pool ------------------------------------------------------

    private fun takeSlot(index: Int, endpoint: UsbEndpoint, size: Int): Slot? {
        val pooled = synchronized(gate) { pool[index].pollFirst() }
        // An endpoint object from another alternate setting may differ in type or size.
        val reusable = pooled?.takeIf { it.endpoint === endpoint }
        if (pooled != null && reusable == null) pooled.request.close()
        val slot = reusable ?: run {
            val request = UsbRequest()
            if (!request.initialize(connection, endpoint)) {
                request.close()
                return null
            }
            Slot(endpoint, request).also { request.clientData = it }
        }
        if (slot.buffer.capacity() < size) {
            try {
                slot.buffer = ByteBuffer.allocateDirect(maxOf(size, MIN_BUFFER))
            } catch (e: OutOfMemoryError) {
                Log.w(TAG, "no memory for a $size byte transfer", e)
                recycle(slot)
                return null
            }
        }
        return slot
    }

    private fun recycle(slot: Slot) {
        val index = endpointIndex(
            slot.endpoint.endpointNumber,
            slot.endpoint.direction == UsbConstants.USB_DIR_IN,
        )
        val keep = slot.buffer.capacity() <= MAX_POOLED_BUFFER && synchronized(gate) {
            (!closing && pool[index].size < MAX_POOLED_SLOTS).also { if (it) pool[index].addFirst(slot) }
        }
        if (!keep) slot.request.close()
    }

    /** Take a slot out of flight and make it available again. */
    private fun retire(slot: Slot) {
        leaveFlight(slot)
        recycle(slot)
    }

    private fun leaveFlight(slot: Slot) = synchronized(gate) {
        inFlight.remove(slot)
        if (inFlight.isEmpty()) gate.notifyAll()
    }

    // ---- Completion -----------------------------------------------------

    private fun reapLoop() {
        onTransferThread()
        var failures = 0
        while (awaitWork()) {
            val request = try {
                // Returns as soon as anything completes. The timeout only
                // bounds how long close() waits when the device is idle.
                connection.requestWait(REAP_POLL_MS)
            } catch (_: TimeoutException) {
                continue
            } catch (e: RuntimeException) {
                Log.w(TAG, "requestWait failed", e)
                null
            }
            val slot = request?.clientData as? Slot
            if (slot != null) {
                failures = 0
                onReaped(slot)
                continue
            }
            failures++
            if (!isAttached() || failures >= MAX_REAP_FAILURES) {
                failInFlight()
                onDeviceLost()
                return
            }
            SystemClock.sleep(REAP_BACKOFF_MS)
        }
    }

    /** Park while there is nothing to reap. Returns false when the reaper should stop. */
    private fun awaitWork(): Boolean = synchronized(gate) {
        while (!sessionActive && inFlight.isEmpty() && !closing) gate.wait()
        !(closing && inFlight.isEmpty())
    }

    private fun onReaped(slot: Slot) {
        val urb = synchronized(slot) {
            slot.queued = false
            slot.urb.also { slot.urb = null }
        }
        leaveFlight(slot)
        if (urb == null || urb.abandoned) {
            recycle(slot)
            return
        }
        val moved = slot.buffer.position()
        val suspicious = if (urb.isIn) moved == 0 && urb.length > 0 else moved < urb.length
        val index = endpointIndex(urb.endpoint, urb.isIn)
        // Later completions on the same endpoint queue up behind an unsettled
        // one so that the importing driver sees them in order.
        val defer = synchronized(gate) {
            (suspicious || unsettled[index] > 0).also { if (it) unsettled[index]++ }
        }
        if (!defer) {
            sink.complete(urb, 0, moved, slot.buffer)
            recycle(slot)
            return
        }
        controlQueue.add {
            val status = if (suspicious && !urb.abandoned) explain(slot.endpoint, urb) else 0
            sink.complete(urb, status, moved, slot.buffer)
            synchronized(gate) { unsettled[index]-- }
            recycle(slot)
        }
    }

    /** Work out why a transfer moved no data, or less than it was given. */
    private fun explain(endpoint: UsbEndpoint, urb: Urb): Int {
        val status = ByteArray(2)
        val read = connection.controlTransfer(
            UsbConstants.USB_DIR_IN or RECIPIENT_ENDPOINT,
            REQ_GET_STATUS,
            0,
            endpoint.address,
            status,
            status.size,
            PROBE_TIMEOUT_MS,
        )
        return when {
            read == 2 && status[0].toInt() and 1 != 0 -> UsbIpWire.EPIPE
            read < 0 && !isAttached() -> UsbIpWire.ESHUTDOWN
            // A legitimate zero-length packet.
            urb.isIn -> 0
            else -> UsbIpWire.EPROTO
        }
    }

    private fun failInFlight() {
        val slots = synchronized(gate) {
            inFlight.toList().also {
                inFlight.clear()
                gate.notifyAll()
            }
        }
        for (slot in slots) {
            val urb = synchronized(slot) {
                slot.queued = false
                slot.urb.also { slot.urb = null }
            }
            if (urb != null) sink.complete(urb, UsbIpWire.ESHUTDOWN, 0, null)
        }
    }

    // ---- Control transfers ----------------------------------------------

    private fun controlLoop() {
        onTransferThread()
        while (true) {
            val task = controlQueue.take()
            if (task === STOP) return
            try {
                task()
            } catch (e: RuntimeException) {
                Log.e(TAG, "control task failed", e)
            }
        }
    }

    private fun runControl(urb: Urb) {
        if (urb.abandoned) return
        try {
            val setup = urb.setup
            val requestType = setup[0].toInt() and 0xFF
            val request = setup[1].toInt() and 0xFF
            val value = u16(setup, 2)
            val index = u16(setup, 4)
            when {
                // The importing machine numbers its own virtual bus.
                requestType == 0x00 && request == REQ_SET_ADDRESS ->
                    sink.complete(urb, 0, 0, null)
                requestType == 0x00 && request == REQ_SET_CONFIGURATION ->
                    sink.complete(urb, statusOf(selectConfiguration(value and 0xFF)), 0, null)
                requestType == 0x01 && request == REQ_SET_INTERFACE ->
                    sink.complete(urb, statusOf(selectAlternate(index and 0xFF, value)), 0, null)
                else -> forwardControl(urb, requestType, request, value, index)
            }
        } catch (e: RuntimeException) {
            Log.e(TAG, "control transfer failed", e)
            sink.complete(urb, UsbIpWire.EPROTO, 0, null)
        }
    }

    private fun forwardControl(urb: Urb, requestType: Int, request: Int, value: Int, index: Int) {
        val deviceToHost = requestType and UsbConstants.USB_DIR_IN != 0
        val length = minOf(u16(urb.setup, 6), urb.length)
        val data = if (deviceToHost) ByteArray(length) else urb.outData
        val started = SystemClock.elapsedRealtime()
        val moved = connection.controlTransfer(
            requestType, request, value, index, data, length, CONTROL_TIMEOUT_MS,
        )
        if (moved >= 0) {
            sink.complete(urb, 0, moved, if (deviceToHost) ByteBuffer.wrap(data) else null)
            return
        }
        // -1 is all the API reports. A stall is by far the most common cause
        // and is routine: it is how devices refuse optional requests.
        val status = when {
            SystemClock.elapsedRealtime() - started >= CONTROL_TIMEOUT_MS -> UsbIpWire.ETIMEDOUT
            !isAttached() -> UsbIpWire.ESHUTDOWN
            else -> UsbIpWire.EPIPE
        }
        sink.complete(urb, status, 0, null)
    }

    private fun selectConfiguration(value: Int): Boolean {
        // Importers unconfigure a device on detach. Android needs it to stay configured.
        if (value == 0) return true
        if (value == configuration.id) {
            // Re-selecting only has to restore the default alternate settings.
            return interfacesById(configuration).values
                .filter { alternates[it.id]?.alternateSetting != it.alternateSetting }
                .all { selectAlternate(it.id, it.alternateSetting) }
        }
        val target = findConfiguration(value) ?: return false
        // The kernel refuses while any interface is claimed or busy.
        cancelAll()
        awaitIdle(DRAIN_MS)
        alternates.values.forEach { connection.releaseInterface(it) }
        alternates.clear()
        val switched = connection.setConfiguration(target)
        if (switched) configuration = target
        return try {
            claimInterfaces()
            switched
        } catch (e: IOException) {
            Log.w(TAG, "could not claim configuration $value: ${e.message}")
            refreshEndpoints()
            false
        }
    }

    private fun selectAlternate(id: Int, alternate: Int): Boolean {
        val config = configuration
        val target = (0 until config.interfaceCount)
            .map { config.getInterface(it) }
            .firstOrNull { it.id == id && it.alternateSetting == alternate }
            ?: return false
        if (!connection.setInterface(target)) return false
        alternates[id] = target
        refreshEndpoints()
        return true
    }

    private fun statusOf(ok: Boolean): Int = when {
        ok -> 0
        isAttached() -> UsbIpWire.EPIPE
        else -> UsbIpWire.ESHUTDOWN
    }

    companion object {
        private const val TAG = "AndroidUsbBackend"

        private const val CONTROL_TIMEOUT_MS = 5_000
        private const val PROBE_TIMEOUT_MS = 500
        private const val REAP_POLL_MS = 200L
        private const val REAP_BACKOFF_MS = 10L
        private const val MAX_REAP_FAILURES = 50
        private const val DRAIN_MS = 1_000L
        private const val CLOSE_JOIN_MS = 1_500L

        private const val MIN_BUFFER = 512
        private const val MAX_POOLED_BUFFER = 128 * 1024
        private const val MAX_POOLED_SLOTS = 8

        private const val REQ_GET_STATUS = 0x00
        private const val REQ_SET_ADDRESS = 0x05
        private const val REQ_GET_DESCRIPTOR = 0x06
        private const val REQ_GET_CONFIGURATION = 0x08
        private const val REQ_SET_CONFIGURATION = 0x09
        private const val REQ_SET_INTERFACE = 0x0B
        private const val RECIPIENT_ENDPOINT = 0x02
        private const val DESC_DEVICE_QUALIFIER = 0x06

        private val STOP: () -> Unit = {}

        private fun endpointIndex(number: Int, isIn: Boolean): Int =
            (number and 0x0F) or (if (isIn) 0x10 else 0)

        private fun u16(bytes: ByteArray, at: Int): Int =
            (bytes[at].toInt() and 0xFF) or ((bytes[at + 1].toInt() and 0xFF) shl 8)

        /**
         * Take over [connection], which is closed again if this fails.
         *
         * @param onDeviceLost called from a transfer thread when the device has disappeared.
         */
        fun open(
            device: UsbDevice,
            connection: UsbDeviceConnection,
            isAttached: () -> Boolean,
            onDeviceLost: () -> Unit,
            onTransferThread: () -> Unit,
        ): AndroidUsbBackend {
            try {
                val address = UsbAddress.fromDeviceName(device.deviceName)
                    ?: throw IOException("Unexpected USB device path ${device.deviceName}")
                val backend = AndroidUsbBackend(
                    device, connection, address, isAttached, onDeviceLost, onTransferThread,
                )
                backend.open()
                return backend
            } catch (e: Exception) {
                connection.close()
                throw e
            }
        }
    }
}
