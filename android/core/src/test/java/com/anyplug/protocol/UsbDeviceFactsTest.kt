package com.anyplug.protocol

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class UsbDeviceFactsTest {
    @Test
    fun `address comes from the device node`() {
        assertEquals(UsbAddress(1, 5), UsbAddress.fromDeviceName("/dev/bus/usb/001/005"))
        assertEquals("2-13", UsbAddress.fromDeviceName("/dev/bus/usb/002/013")?.busId)
        assertNull(UsbAddress.fromDeviceName("/dev/bus/usb/001"))
        assertNull(UsbAddress.fromDeviceName(""))
    }

    @Test
    fun `descriptor fields are little-endian`() {
        val raw = RawDescriptors(device(bcdUsb = 0x0210, ep0 = 64))
        assertEquals(0x0210, raw.bcdUsb)
        assertEquals(64, raw.maxPacketSize0)
        assertEquals(0x0123, raw.bcdDevice)
    }

    @Test
    fun `missing or malformed descriptors do not throw`() {
        assertNull(RawDescriptors(null).bcdDevice)
        assertNull(RawDescriptors(ByteArray(4)).bcdDevice)
        assertEquals(emptyList<Any>(), RawDescriptors(byteArrayOf(0, 0, 0)).endpoints)
        assertEquals(UsbIpWire.SPEED_FULL, guessSpeed(RawDescriptors(null), false))
    }

    @Test
    fun `speed guess`() {
        val superSpeed = device(0x0320, 9) + endpoint(2, 1024)
        val wheel = device(0x0200, 64) + endpoint(3, 64)
        val mouse = device(0x0110, 8) + endpoint(3, 8)
        val flashDrive = device(0x0200, 64) + endpoint(2, 512)

        assertEquals(UsbIpWire.SPEED_SUPER, guessSpeed(RawDescriptors(superSpeed), false))
        assertEquals(UsbIpWire.SPEED_FULL, guessSpeed(RawDescriptors(wheel), false))
        assertEquals(UsbIpWire.SPEED_HIGH, guessSpeed(RawDescriptors(wheel), true))
        assertEquals(UsbIpWire.SPEED_LOW, guessSpeed(RawDescriptors(mouse), false))
        assertEquals(UsbIpWire.SPEED_HIGH, guessSpeed(RawDescriptors(flashDrive), false))
    }

    @Test
    fun `sysfs speeds`() {
        assertEquals(UsbIpWire.SPEED_LOW, speedFromSysfs("1.5\n"))
        assertEquals(UsbIpWire.SPEED_HIGH, speedFromSysfs("480"))
        assertEquals(UsbIpWire.SPEED_SUPER, speedFromSysfs("5000"))
        assertNull(speedFromSysfs("unknown"))
    }

    private fun device(bcdUsb: Int, ep0: Int): ByteArray = byteArrayOf(
        18, 1, (bcdUsb and 0xFF).toByte(), (bcdUsb shr 8).toByte(), 0, 0, 0, ep0.toByte(),
        0x4C, 0x05, 0xE6.toByte(), 0x0C, 0x23, 0x01, 1, 2, 0, 1,
    )

    private fun endpoint(type: Int, size: Int): ByteArray = byteArrayOf(
        7, 5, 0x81.toByte(), type.toByte(), (size and 0xFF).toByte(), (size shr 8).toByte(), 4,
    )
}
