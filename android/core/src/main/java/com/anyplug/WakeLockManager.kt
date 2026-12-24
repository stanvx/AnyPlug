package com.anyplug

/**
 * Keeps the CPU and the Wi-Fi radio responsive while a client is using a
 * shared device. Without a client neither is held, so sharing an idle device
 * costs little battery.
 *
 * Calls are idempotent: a second acquire does not need a second release.
 */
interface WakeLockManager {
    /** A client has imported the device. */
    fun acquireTransferWakeLock()

    /** The client has gone. */
    fun releaseTransferWakeLock()
}
