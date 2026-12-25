package com.anyplug.discovery

/**
 * TXT record of the mDNS service, the same as that of the desktop server
 * (`server/usbip-server/src/discovery.rs`).
 *
 * Everybody on the network can read it. A server that only serves paired
 * computers therefore says no more than that.
 */
object AdvertisedService {
    const val TYPE = "_usbip._tcp"

    /** An entry, `key=value`, has at most 255 bytes, and Android wants one less. */
    private const val MAX_DEVICES_VALUE = 254 - "devices=".length

    fun txtRecord(
        allowUnpaired: Boolean,
        name: String,
        vid: Int,
        pid: Int,
        busId: String,
    ): Map<String, String> {
        val version = "version" to "1.1.1"
        if (!allowUnpaired) return mapOf(version, "pairing" to "required")
        val head = "vid=0x%04x,pid=0x%04x,bus=%s,n=".format(vid, pid, busId)
        var label = name.map { if (it in ",=") ' ' else it }.joinToString("").trim()
        while (head.length + label.toByteArray().size > MAX_DEVICES_VALUE) label = label.dropLast(1)
        return mapOf(version, "devices" to head + label.trimEnd())
    }
}
