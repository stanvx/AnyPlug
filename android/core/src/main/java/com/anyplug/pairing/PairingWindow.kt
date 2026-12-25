package com.anyplug.pairing

/**
 * The time during which a computer can pair with this device: a code works once,
 * for a few minutes, and not after a few wrong attempts from anybody.
 *
 * Kept in memory only, so the app forgets the code when it ends.
 */
class PairingWindow(private val nowMs: () -> Long = { System.nanoTime() / 1_000_000 }) {
    private class Offer(val key: ByteArray, val endsAt: Long, var failures: Int = 0)

    private val lock = Any()
    private var offer: Offer? = null

    val isOpen: Boolean get() = synchronized(lock) { current() != null }

    /** Makes a new code; an earlier one stops working. Slow, not for the main thread. */
    fun open(lifetimeMs: Long = LIFETIME_MS): PairingCode {
        val code = PairingCode.generate()
        val key = code.deriveKey()
        synchronized(lock) { offer = Offer(key, nowMs() + lifetimeMs) }
        return code
    }

    fun close() = synchronized(lock) { offer = null }

    /**
     * Checks one attempt. [verify] gets the key and throws [SecurityFailure] if
     * the other side does not know it. Success uses up the code. Attempts are
     * checked one at a time, so nobody gets more of them by being quick.
     *
     * @return what [verify] returned, or null if the attempt failed
     */
    internal fun <T : Any> attempt(verify: (ByteArray) -> T): T? = synchronized(lock) {
        val current = current() ?: return null
        try {
            verify(current.key).also { offer = null }
        } catch (e: SecurityFailure) {
            current.failures++
            if (current.failures >= MAX_FAILURES) offer = null
            null
        }
    }

    private fun current(): Offer? = offer?.takeIf { nowMs() < it.endsAt }

    companion object {
        const val LIFETIME_MS = 5 * 60_000L
        const val MAX_FAILURES = 5
    }
}
