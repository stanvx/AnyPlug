package com.anyplug.client

import com.anyplug.protocol.UsbIpWire
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException

class RemoteImportTest {
    private val record = UsbIpWire.DeviceRecord(
        "/sys/devices/x", "3-2", 3, 7, 3, 0x046D, 0xC24F, 0x8900, 0, 0, 0, 1, 1, 2,
    )

    @Test
    fun `import reads the reply and leaves later bytes for the kernel`() {
        val input = ByteArrayInputStream(UsbIpWire.encodeImportReply(record) + byteArrayOf(42))
        val output = ByteArrayOutputStream()

        assertEquals(record, importRemoteDevice(input, output, "3-2"))
        assertArrayEquals(UsbIpWire.encodeImportRequest("3-2"), output.toByteArray())
        assertEquals(42, input.read())
    }

    @Test
    fun `refusal explains itself`() {
        assertTrue(failure(UsbIpWire.encodeImportError(UsbIpWire.ST_DEV_BUSY)).contains("in use"))
        assertTrue(failure(UsbIpWire.encodeImportError(UsbIpWire.ST_NODEV)).contains("3-2"))
        assertTrue(failure(UsbIpWire.encodeOpCommon(0x0007)).contains("USB/IP"))
    }

    @Test
    fun `a different device is not accepted`() {
        assertThrows(IOException::class.java) {
            importRemoteDevice(
                ByteArrayInputStream(UsbIpWire.encodeImportReply(record)),
                ByteArrayOutputStream(),
                "1-1",
            )
        }
    }

    private fun failure(reply: ByteArray): String =
        assertThrows(IOException::class.java) {
            importRemoteDevice(ByteArrayInputStream(reply), ByteArrayOutputStream(), "3-2")
        }.message.orEmpty()
}
