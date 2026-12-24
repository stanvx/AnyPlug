package com.anyplug.client

import com.anyplug.protocol.UsbIpWire

/** One virtual port, as listed in the `status` file of the kernel's vhci_hcd driver. */
data class VhciPort(val number: Int, val superSpeed: Boolean?, val state: Int) {
    val isFree: Boolean get() = state == STATE_NULL

    companion object {
        /** `VDEV_ST_NULL` in the kernel: nothing attached. */
        const val STATE_NULL = 4
    }
}

/**
 * Parse vhci_hcd `status` text.
 *
 * Since Linux 4.13 each line starts with the hub type:
 * `hs  0000 004 000 00000000 000000 0-0`. Older kernels have no such column
 * and one kind of port: `000 004 000 000 000 0000000000000000 0-0`.
 */
fun parseVhciStatus(text: String): List<VhciPort> = text.lineSequence().mapNotNull { line ->
    val columns = line.trim().split(Regex("\\s+"))
    val hub = columns[0]
    val typed = hub == "hs" || hub == "ss"
    val at = if (typed) 1 else 0
    val number = columns.getOrNull(at)?.toIntOrNull() ?: return@mapNotNull null
    val state = columns.getOrNull(at + 1)?.toIntOrNull() ?: return@mapNotNull null
    VhciPort(number, if (typed) hub == "ss" else null, state)
}.toList()

/** Free ports that accept a device of [speed]. */
fun freeVhciPorts(ports: List<VhciPort>, speed: Int): List<VhciPort> {
    val wantsSuper = speed >= UsbIpWire.SPEED_SUPER
    return ports.filter { it.isFree && (it.superSpeed == null || it.superSpeed == wantsSuper) }
}
