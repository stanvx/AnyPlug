package com.anyplug

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.net.wifi.WifiManager
import android.os.Binder
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.lifecycle.LifecycleService
import com.anyplug.client.ClientSupport
import com.anyplug.client.ServerLink
import com.anyplug.client.UsbIpClient
import com.anyplug.client.serverAddress
import com.anyplug.discovery.RestProbe
import com.anyplug.discovery.ServerAdvertiser
import com.anyplug.discovery.ServerDiscovery
import com.anyplug.discovery.ServerEndpoint
import com.anyplug.model.DiscoveredServer
import com.anyplug.model.RemoteDevice
import com.anyplug.pairing.PairingCode
import com.anyplug.pairing.PairingController
import com.anyplug.protocol.UsbAddress
import com.anyplug.server.UsbIpServer
import com.anyplug.server.UsbIpServer.UsbDeviceFilter
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import java.io.File

/**
 * Foreground service that keeps the USB/IP connection alive.
 *
 * Runs either as server (exporting a local USB device) or, on rooted devices,
 * as client (importing a remote one, see [ClientSupport]).
 */
class AnyPlugService : LifecycleService(), WakeLockManager {

    private val binder = LocalBinder()
    private val serviceScope = CoroutineScope(Dispatchers.IO + SupervisorJob())

    /** One-shot error events propagated to the UI layer. */
    private val _errors = MutableSharedFlow<String>(extraBufferCapacity = 1)
    val errors: SharedFlow<String> = _errors.asSharedFlow()

    /** Reactive state observers — UI collects this to redraw when mode changes. */
    private val _state = MutableStateFlow(Mode.IDLE)
    val state: StateFlow<Mode> = _state.asStateFlow()

    /**
     * mDNS-based LAN discovery for USB/IP servers.
     * Created in [onCreate] and started/stopped via [startDiscovery] / [stopDiscovery].
     */
    private var serverDiscovery: ServerDiscovery? = null

    /**
     * mDNS advertiser for when this device is running as a USB/IP server.
     */
    private var serverAdvertiser: ServerAdvertiser? = null

    /**
     * Stream of currently-discovered servers. UI collects this to render
     * the LAN client panel. Empty when discovery is not running.
     */
    val discoveredServers: StateFlow<List<DiscoveredServer>>
        get() = serverDiscovery?.servers
            ?: MutableStateFlow(emptyList())

    /** Who may use the shared device, and which servers we know. */
    val pairing: PairingController by lazy {
        PairingController(
            directory = File(noBackupFilesDir, "pairing"),
            ownName = Build.MODEL,
            scope = serviceScope,
            onAccessChanged = ::onAccessChanged,
            onError = { _errors.tryEmit(it) },
            log = { Log.i(TAG, it) },
        )
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private var transferWakeLock: PowerManager.WakeLock? = null
    private var wifiLocks: List<WifiManager.WifiLock> = emptyList()

    // The current runner. A background job that finishes compares itself with
    // these to find out whether it has been replaced or stopped meanwhile.
    @Volatile
    private var serverRunner: UsbIpServer? = null

    @Volatile
    private var clientRunner: UsbIpClient? = null

    /** The latest server or client. The next one waits for it to let go of the device. */
    private var runnerJob: Job? = null

    /** Bus ID of the shared device, or null while nothing is shared. */
    @Volatile
    private var sharedBusId: String? = null

    /** Whether this device can use remote USB devices at all. */
    val clientSupport: ClientSupport by lazy { ClientSupport.detect() }

    enum class Mode { SERVER, CONNECTING, CLIENT, IDLE, AWAITING_DEVICE }

    @Volatile
    var currentMode: Mode = Mode.IDLE
        private set

    /** Works without an activity, unlike the receivers that refresh the device lists. */
    private val detachReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val device = intent.usbDeviceExtra() ?: return
            val busId = UsbAddress.fromDeviceName(device.deviceName)?.busId
            if (busId != null && busId == sharedBusId) onDeviceDisconnected()
        }
    }

    /** Advertises the shared device again, and disconnects those who lost access. */
    private fun onAccessChanged() {
        serverRunner?.endDisallowed()
        advertise()
    }

    private fun advertise() {
        val busId = sharedBusId ?: return
        serverAdvertiser?.register(
            sharedDeviceName,
            lastSharedVid,
            lastSharedPid,
            busId,
            allowUnpaired = pairing.access.isAllowed(null),
        )
    }

    /** Last-shared VID/PID — used for auto-reconnect on USB re-plug. */
    private var lastSharedVid: Int = 0
    private var lastSharedPid: Int = 0

    companion object {
        private const val CHANNEL_ID = "anyplug_channel"
        private const val WAKE_LOCK_TAG = "anyplug:wakelock"
        private const val TRANSFER_WAKE_LOCK_TAG = "anyplug:transferwake"
        private const val WIFI_LOCK_TAG = "anyplug:wifi"
        private const val TAG = "AnyPlugService"
        private const val API_PORT = 3241
        private const val SESSION_WAKE_LOCK_TIMEOUT_MS = 60L * 60L * 1000L
    }

    inner class LocalBinder : Binder() {
        fun getService(): AnyPlugService = this@AnyPlugService
    }

    override fun onBind(intent: Intent): IBinder {
        super.onBind(intent)
        return binder
    }

    override fun onCreate() {
        super.onCreate()

        // Create the notification channel up-front so startForeground()
        // never throws IllegalArgumentException on API 26+.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "AnyPlug Service",
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = "Keeps the USB/IP connection alive"
                setShowBadge(false)
            }
            val nm = getSystemService(NotificationManager::class.java)
            nm.createNotificationChannel(channel)
        }

        // Acquire partial wake lock (keep CPU on, screen can sleep).
        // Safety timeout ensures the lock can never be held forever if
        // the service is killed without releasing.
        val pm = getSystemService(POWER_SERVICE) as PowerManager
        wakeLock = pm.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK,
            WAKE_LOCK_TAG,
        )
        wakeLock?.setReferenceCounted(false)

        // Held for as long as a client is connected.
        transferWakeLock = pm.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK,
            TRANSFER_WAKE_LOCK_TAG,
        )
        transferWakeLock?.setReferenceCounted(false)
        wifiLocks = createWifiLocks()

        // mDNS LAN discovery — starts lazily via [startDiscovery] so the
        // multicast lock is not held before the user opens the client panel.
        serverDiscovery = ServerDiscovery(applicationContext, serviceScope)
        serverAdvertiser = ServerAdvertiser(applicationContext)
        registerReceiverSafely(detachReceiver, UsbManager.ACTION_USB_DEVICE_DETACHED)
    }

    /**
     * Without a lock, Wi-Fi power saving delays incoming packets by up to a
     * beacon interval (about 100 ms) or more.
     *
     * Low-latency mode exists since Android 10 and only takes effect while
     * the app is in the foreground with the screen on. The high-performance
     * lock covers the rest of the time up to Android 13; later versions treat
     * it as low-latency as well.
     */
    @Suppress("DEPRECATION")
    private fun createWifiLocks(): List<WifiManager.WifiLock> {
        val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            ?: return emptyList()
        val modes = mutableListOf(WifiManager.WIFI_MODE_FULL_HIGH_PERF)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            modes += WifiManager.WIFI_MODE_FULL_LOW_LATENCY
        }
        return modes.map { mode ->
            wifi.createWifiLock(mode, WIFI_LOCK_TAG).apply { setReferenceCounted(false) }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        super.onStartCommand(intent, flags, startId)

        // Auto-reconnect: if a previously-shared device is plugged back in,
        // restart the server without requiring the user to open the app.
        if (intent?.action == UsbManager.ACTION_USB_DEVICE_ATTACHED &&
            currentMode == Mode.AWAITING_DEVICE) {
            val device = intent.usbDeviceExtra()
            if (device != null && isLastShared(device)) {
                val name = device.productName ?: device.deviceName
                Log.i("AnyPlugService", "Reconnected: auto-restarting server for $name")
                startServer(name, lastSharedVid, lastSharedPid)
            }
        }

        val notificationIntent =
            packageManager.getLaunchIntentForPackage(packageName)
                ?: Intent()
        val pendingIntent = PendingIntent.getActivity(
            this,
            0,
            notificationIntent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle("AnyPlug")
            .setContentText("Service running")
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentIntent(pendingIntent)
            .setOngoing(true)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .build()

        startForeground(1001, notification)

        // The work may have failed or been stopped before this ran.
        if (currentMode == Mode.IDLE) {
            leaveForeground()
            stopSelf()
        }

        // A restarted process has lost the USB permission and the connection,
        // so there would be nothing left to run.
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        serviceScope.cancel()
        serverDiscovery?.dispose()
        serverDiscovery = null
        serverAdvertiser?.unregister()
        serverAdvertiser = null
        unregisterReceiver(detachReceiver)
        stopRunners()
        releaseSessionWakeLock()
        releaseTransferWakeLock()
        super.onDestroy()
    }

    // ─── Public API ──────────────────────────────────────────

    /**
     * Begin mDNS discovery for USB/IP servers on the LAN. Idempotent.
     * Discovery is opt-in so the multicast lock is not held until the
     * user actually opens the client panel.
     */
    fun startDiscovery() {
        // Finding servers is pointless if none of them can be used.
        if (!clientSupport.canConnect) return
        serverDiscovery?.start()
    }

    /**
     * Stop mDNS discovery and release the multicast lock. Idempotent.
     */
    fun stopDiscovery() {
        serverDiscovery?.stop()
    }

    /**
     * Recreate the mDNS discovery session. Use when the user pulls to
     * refresh or taps a manual refresh button — addresses the case
     * where JmDNS bound to a stale network state at boot and never
     * recovered. Safe to call when discovery is not running.
     */
    fun restartDiscovery() {
        if (!clientSupport.canConnect) return
        serverDiscovery?.restart()
    }

    // ─── State queries ─────────────────────────────────────────

    /**
     * The name of the device currently being shared (server mode) or
     * the host being connected to (client mode). Empty when idle.
     */
    private var sharedDeviceName: String = ""

    /**
     * True when the service is actively sharing or importing a device.
     */
    fun isRunning(): Boolean = currentMode != Mode.IDLE

    /**
     * Returns a human-readable mode description for the StatusCard.
     * Example: "Server — sharing USB Drive" or "Client — using 1-1 from 192.168.1.5"
     */
    fun getModeText(): String = modeText(currentMode, sharedDeviceName)

    /** Whether the user chose to share this kind of device, so it may be shared again unasked. */
    fun isLastShared(device: UsbDevice): Boolean =
        device.vendorId == lastSharedVid && device.productId == lastSharedPid

    /** The name of the device currently being exported, or empty when idle. */
    fun getSharedDeviceName(): String = sharedDeviceName

    /**
     * Start exporting a USB device. The service becomes a USB/IP server.
     *
     * Errors are emitted via [errors] so the UI can show meaningful feedback.
     */
    fun startServer(deviceName: String, vid: Int, pid: Int) {
        // Promote from bound-only to started+foreground so the system
        // doesn't kill the service while a USB/IP connection is live.
        startServiceCompat()
        stopRunners()

        lastSharedVid = vid
        lastSharedPid = pid
        Log.i(TAG, "startServer: $deviceName (vid=$vid pid=$pid)")
        acquireSessionWakeLock()

        val runner = UsbIpServer(
            context = this,
            deviceFilter = UsbDeviceFilter(vid, pid),
            access = pairing.access,
            wakeLockManager = this,
        )
        serverRunner = runner
        setMode(Mode.SERVER, deviceName)
        launchRunner {
            val error = failureOf {
                runner.start { busId ->
                    if (serverRunner === runner) {
                        sharedBusId = busId
                        advertise()
                    }
                }
            }
            if (serverRunner !== runner) return@launchRunner
            if (error == null) {
                // Nobody asked it to stop, so the device has gone.
                onDeviceDisconnected()
            } else {
                Log.e(TAG, "Server failed", error)
                _errors.tryEmit(error.message ?: "Sharing failed: ${error.javaClass.simpleName}")
                stop()
            }
        }
    }

    /**
     * Start importing a USB device from a remote server. Only possible on
     * rooted devices, see [clientSupport].
     *
     * Errors are emitted via [errors] so the UI can show meaningful feedback.
     */
    fun startClient(serverHost: String, serverPort: Int, busId: String) {
        if (!clientSupport.canConnect) {
            _errors.tryEmit(clientSupport.message)
            return
        }
        if (serverHost.isBlank() || serverPort !in 1..65535) {
            _errors.tryEmit("Invalid server address: $serverHost:$serverPort")
            return
        }
        startServiceCompat()
        stopRunners()
        acquireSessionWakeLock()

        val label = "$busId from $serverHost"
        val runner = UsbIpClient(
            apkPath = applicationInfo.sourceDir,
            serverHost = serverHost,
            serverPort = serverPort,
            busId = busId,
            pairings = pairing.store,
            onServerProven = {
                pairing.recordServer(it, serverAddress(serverHost, serverPort))
            },
        )
        clientRunner = runner
        setMode(Mode.CONNECTING, label)
        launchRunner {
            val error = failureOf {
                runner.run {
                    if (clientRunner === runner) {
                        setMode(Mode.CLIENT, label)
                        acquireTransferWakeLock()
                        rememberServer(serverHost, serverPort)
                    }
                }
            }
            if (clientRunner !== runner) return@launchRunner
            Log.w(TAG, "Client ended", error)
            _errors.tryEmit(error?.message ?: "The remote USB device was disconnected.")
            stop()
        }
    }

    /**
     * Pair with a server that shows [code]. The outcome is a message in
     * [errors], or an entry in the list of servers.
     */
    fun pairWithServer(host: String, port: Int, code: String, onPaired: (name: String) -> Unit) {
        val parsed = PairingCode.parse(code)
        if (parsed == null) {
            _errors.tryEmit("A pairing code looks like 7K2M-Q9XD-4HVT.")
            return
        }
        launchReporting {
            val identity = pairing.store.identity
            val server = ServerLink.pair(host, port, identity, parsed, Build.MODEL)
            pairing.store.addServer(server.key, server.name, serverAddress(host, port))
            pairing.refresh()
            withContext(Dispatchers.Main) { onPaired(server.name) }
        }
    }

    /** Ask a server for its devices, which it does not advertise to everybody. */
    fun listDevices(host: String, port: Int, onListed: (List<RemoteDevice>) -> Unit) {
        launchReporting {
            val store = pairing.store
            val devices = ServerLink.open(host, port, store.identity, store.servers).use { link ->
                link.listDevices().map {
                    val id = "%04x:%04x".format(it.vendorId, it.productId)
                    RemoteDevice("USB device $id", it.busId, it.vendorId, it.productId)
                }
            }
            if (devices.isEmpty()) {
                _errors.tryEmit("$host does not share a USB device right now.")
            } else {
                withContext(Dispatchers.Main) { onListed(devices) }
            }
        }
    }

    private fun launchReporting(block: suspend () -> Unit) {
        serviceScope.launch {
            val error = failureOf { block() } ?: return@launch
            Log.w(TAG, "request to a server failed", error)
            _errors.tryEmit(error.message ?: "The server could not be reached.")
        }
    }

    /** Remember a server that worked, so the next launch can offer it at once. */
    private fun rememberServer(host: String, wirePort: Int) {
        serviceScope.launch {
            val endpoint = RestProbe.probe(host, API_PORT)?.copy(wirePort = wirePort)
                ?: ServerEndpoint(host = host, apiPort = API_PORT, wirePort = wirePort)
            serverDiscovery?.saveLastKnown(endpoint)
        }
    }

    /** Run [block] once the previous runner has released the device and the port. */
    private fun launchRunner(block: suspend CoroutineScope.() -> Unit) {
        val previous = runnerJob
        runnerJob = serviceScope.launch {
            previous?.join()
            block()
        }
    }

    private inline fun failureOf(block: () -> Unit): Exception? = try {
        block()
        null
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        e
    }

    private fun startServiceCompat() {
        val intent = Intent(this, AnyPlugService::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(intent)
        } else {
            startService(intent)
        }
    }

    /**
     * Called when the shared USB device is physically unplugged.
     * Stops the server but keeps the service alive so it can
     * auto-re-share when the same device is plugged back in.
     */
    fun onDeviceDisconnected() {
        if (currentMode != Mode.SERVER) return
        Log.i(TAG, "Device '$sharedDeviceName' disconnected — awaiting reconnect")
        stopRunners()
        setMode(Mode.AWAITING_DEVICE, sharedDeviceName)
        releaseSessionWakeLock()
    }

    /**
     * Stop all USB/IP activity.
     */
    fun stop() {
        stopRunners()
        setMode(Mode.IDLE, "")
        releaseSessionWakeLock()
        releaseTransferWakeLock()
        leaveForeground()
        stopSelf()
    }

    /** Ask the current server or client to finish. Its job cleans up in the background. */
    private fun stopRunners() {
        val server = serverRunner
        val client = clientRunner
        serverRunner = null
        clientRunner = null
        sharedBusId = null
        serverAdvertiser?.unregister()
        server?.stop()
        client?.stop()
    }

    private fun setMode(mode: Mode, deviceName: String) {
        sharedDeviceName = deviceName
        currentMode = mode
        _state.value = mode
    }

    private fun leaveForeground() {
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
    }

    private fun acquireSessionWakeLock() {
        if (wakeLock?.isHeld == false) wakeLock?.acquire(SESSION_WAKE_LOCK_TIMEOUT_MS)
    }

    private fun releaseSessionWakeLock() {
        if (wakeLock?.isHeld == true) wakeLock?.release()
    }

    /** Keep the CPU and Wi-Fi awake while a client is connected. */
    override fun acquireTransferWakeLock() {
        transferWakeLock?.acquire()
        wifiLocks.forEach { it.acquire() }
    }

    override fun releaseTransferWakeLock() {
        if (transferWakeLock?.isHeld == true) transferWakeLock?.release()
        wifiLocks.filter { it.isHeld }.forEach { it.release() }
    }

    /**
     * Check whether the transfer wake lock is currently held.
     * Used for testing and diagnostics.
     */
    fun isTransferWakeLockHeld(): Boolean {
        return transferWakeLock?.isHeld == true
    }
}

/** Status line for [mode]. Only claims a connection once the kernel has the device. */
fun modeText(mode: AnyPlugService.Mode, deviceName: String): String = when (mode) {
    AnyPlugService.Mode.SERVER -> "Server — sharing $deviceName"
    AnyPlugService.Mode.CONNECTING -> "Client — connecting to $deviceName"
    AnyPlugService.Mode.CLIENT -> "Client — using $deviceName"
    AnyPlugService.Mode.AWAITING_DEVICE -> "Awaiting $deviceName..."
    AnyPlugService.Mode.IDLE -> ""
}
