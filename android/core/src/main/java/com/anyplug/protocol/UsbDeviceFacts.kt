package com.anyplug.protocol

/** Bus and device number of a local USB device, from its `/dev/bus/usb/BBB/DDD` node. */
data class UsbAddress(val busNum: Int, val devNum: Int) {
    /**
     * The bus ID advertised on the wire.
     *
     * Linux derives real bus IDs from the port topology ("1-1.4"), which
     * Android hides from apps. Importers treat the value as an opaque string,
     * so bus and device number are enough to be unique and stable while the
     * device stays plugged in.
     */
    val busId: String get() = "$busNum-$devNum"

    companion object {
        private val NODE = Regex("""/(\d{1,5})/(\d{1,5})$""")

        fun fromDeviceName(deviceName: String): UsbAddress? {
            val match = NODE.find(deviceName) ?: return null
            val bus = match.groupValues[1].toInt()
            val dev = match.groupValues[2].toInt()
            if (bus !in 1..0xFFFF || dev !in 1..0xFFFF) return null
            return UsbAddress(bus, dev)
        }
    }
}

/** Facts read from the raw descriptors that Android has no accessors for. */
class RawDescriptors(private val bytes: ByteArray?) {
    private val hasDevice = bytes != null && bytes.size >= 18 && bytes[1].toInt() == 1

    private fun u8(offset: Int): Int = bytes!![offset].toInt() and 0xFF

    val bcdUsb: Int? get() = if (hasDevice) u8(2) or (u8(3) shl 8) else null
    val maxPacketSize0: Int? get() = if (hasDevice) u8(7) else null
    val bcdDevice: Int? get() = if (hasDevice) u8(12) or (u8(13) shl 8) else null

    /** (bmAttributes and 3, wMaxPacketSize and 0x7FF) for each endpoint descriptor. */
    val endpoints: List<Pair<Int, Int>>
        get() {
            val raw = bytes ?: return emptyList()
            val found = mutableListOf<Pair<Int, Int>>()
            var at = 0
            while (at + 2 <= raw.size) {
                val length = u8(at)
                if (length < 2 || at + length > raw.size) break
                if (u8(at + 1) == 5 && length >= 7) {
                    found += (u8(at + 3) and 3) to ((u8(at + 4) or (u8(at + 5) shl 8)) and 0x7FF)
                }
                at += length
            }
            return found
        }
}

/**
 * Best guess at the connection speed. `UsbDevice` exposes no speed in the
 * public API, and SELinux normally hides the sysfs `speed` file from apps.
 *
 * The reasoning:
 * - A SuperSpeed connection reports bMaxPacketSize0 as the exponent 9.
 * - A device that can run at high speed must answer a DEVICE_QUALIFIER
 *   request, and one that is limited to full speed must stall it. Phone and
 *   TV ports are high-speed capable, so "can" is taken to mean "does". A
 *   high-speed device behind a full-speed hub is reported wrongly.
 * - Low-speed devices have an 8-byte endpoint 0 and only interrupt endpoints
 *   of up to 8 bytes. A few full-speed devices look the same; reporting them
 *   as low speed is harmless because both use 1 ms intervals.
 */
fun guessSpeed(raw: RawDescriptors, answersDeviceQualifier: Boolean): Int {
    val bcdUsb = raw.bcdUsb ?: return UsbIpWire.SPEED_FULL
    if (bcdUsb >= 0x0300 && raw.maxPacketSize0 == 9) return UsbIpWire.SPEED_SUPER
    if (bcdUsb >= 0x0200 && answersDeviceQualifier) return UsbIpWire.SPEED_HIGH
    val endpoints = raw.endpoints
    if (endpoints.any { (type, size) -> type == 2 && size == 512 }) return UsbIpWire.SPEED_HIGH
    val looksLow = raw.maxPacketSize0 == 8 &&
        endpoints.isNotEmpty() &&
        endpoints.all { (type, size) -> type == 3 && size <= 8 }
    return if (looksLow) UsbIpWire.SPEED_LOW else UsbIpWire.SPEED_FULL
}

/** Map the sysfs `speed` attribute (megabits per second) to a wire speed code. */
fun speedFromSysfs(value: String): Int? = when (value.trim()) {
    "1.5" -> UsbIpWire.SPEED_LOW
    "12" -> UsbIpWire.SPEED_FULL
    "480" -> UsbIpWire.SPEED_HIGH
    "5000", "10000", "20000" -> UsbIpWire.SPEED_SUPER
    else -> null
}
