package com.anyplug.protocol

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.EOFException

/** Golden vectors are written out by hand from the kernel's usbip_protocol documentation. */
class UsbIpWireTest {
    private val record = UsbIpWire.DeviceRecord(
        path = "/sys/bus/usb/devices/1-5",
        busId = "1-5",
        busNum = 1,
        devNum = 5,
        speed = UsbIpWire.SPEED_HIGH,
        vendorId = 0x054C,
        productId = 0x0CE6,
        bcdDevice = 0x0100,
        deviceClass = 0xEF,
        deviceSubclass = 2,
        deviceProtocol = 1,
        configurationValue = 1,
        numConfigurations = 1,
        numInterfaces = 2,
    )
    private val exported = UsbIpWire.ExportedDevice(
        record,
        listOf(UsbIpWire.InterfaceRecord(3, 0, 0), UsbIpWire.InterfaceRecord(0xFF, 0x5D, 1)),
    )

    private val recordTail = hex(
        "00000001 00000005 00000003 054c 0ce6 0100 ef 02 01 01 01 02",
    )

    @Test
    fun `operation codes match the kernel`() {
        assertArrayEquals(hex("0111 8005 00000000"), UsbIpWire.encodeOpCommon(0x8005))
        assertEquals(0x8005, UsbIpWire.OP_REQ_DEVLIST)
        assertEquals(0x0005, UsbIpWire.OP_REP_DEVLIST)
        assertEquals(0x8003, UsbIpWire.OP_REQ_IMPORT)
        assertEquals(0x0003, UsbIpWire.OP_REP_IMPORT)
    }

    @Test
    fun `device list reply has fixed-size records followed by interfaces`() {
        val reply = UsbIpWire.encodeDeviceListReply(listOf(exported))

        assertEquals(8 + 4 + 312 + 2 * 4, reply.size)
        assertArrayEquals(hex("0111 0005 00000000 00000001"), reply.copyOfRange(0, 12))
        assertArrayEquals(padded("/sys/bus/usb/devices/1-5", 256), reply.copyOfRange(12, 268))
        assertArrayEquals(padded("1-5", 32), reply.copyOfRange(268, 300))
        assertArrayEquals(recordTail, reply.copyOfRange(300, 324))
        assertArrayEquals(hex("03000000 ff5d0100"), reply.copyOfRange(324, 332))
    }

    @Test
    fun `empty device list is header and zero count`() {
        assertArrayEquals(
            hex("0111 0005 00000000 00000000"),
            UsbIpWire.encodeDeviceListReply(emptyList()),
        )
    }

    @Test
    fun `import reply ends with the device record`() {
        val reply = UsbIpWire.encodeImportReply(record)

        assertEquals(320, reply.size)
        assertArrayEquals(hex("0111 0003 00000000"), reply.copyOfRange(0, 8))
        assertArrayEquals(recordTail, reply.copyOfRange(296, 320))
    }

    @Test
    fun `refused import is only the header`() {
        assertArrayEquals(hex("0111 0003 00000002"), UsbIpWire.encodeImportError(2))
    }

    @Test
    fun `import request carries a padded bus id`() {
        val request = UsbIpWire.encodeImportRequest("1-5")

        assertArrayEquals(hex("0111 8003 00000000"), request.copyOfRange(0, 8))
        assertArrayEquals(padded("1-5", 32), request.copyOfRange(8, 40))
        assertEquals(40, request.size)
        assertEquals("1-5", UsbIpWire.decodeBusId(request.copyOfRange(8, 40)))
    }

    @Test
    fun `device record round-trips`() {
        val bytes = UsbIpWire.encodeImportReply(record).copyOfRange(8, 320)
        assertEquals(record, UsbIpWire.decodeDeviceRecord(bytes))
        assertEquals(0x00010005, record.devId)
    }

    @Test
    fun `CMD_SUBMIT for a control read decodes`() {
        val header = hex(
            "00000001 00000d05 0001000f 00000001 00000000" +
                "00000200 00000040 ffffffff 00000000 00000004" +
                "8006000100004000",
        )
        val submit = UsbIpWire.decodeCommand(header) as UsbIpWire.Submit

        assertEquals(0x0D05, submit.seqnum)
        assertEquals(0x0001000F, submit.devId)
        assertTrue(submit.isIn)
        assertEquals(0, submit.endpoint)
        assertEquals(0x200, submit.transferFlags)
        assertEquals(64, submit.length)
        assertEquals(-1, submit.startFrame)
        assertEquals(0, submit.numberOfPackets)
        assertEquals(4, submit.interval)
        assertArrayEquals(hex("8006000100004000"), submit.setup)
    }

    @Test
    fun `CMD_UNLINK decodes its target`() {
        val header = hex("00000002 00000009 00010005 00000000 00000000 00000007") + ByteArray(24)
        assertEquals(UsbIpWire.Unlink(9, 0x00010005, 7), UsbIpWire.decodeCommand(header))
    }

    @Test
    fun `RET_SUBMIT is a 48-byte header followed by data`() {
        val buffer = UsbIpWire.beginRetSubmit(0x0D05, 0, 4, 4)
        buffer.put(hex("deadbeef"))
        assertArrayEquals(
            hex(
                "00000003 00000d05 00000000 00000000 00000000" +
                    "00000000 00000004 00000000 00000000 00000000" +
                    "0000000000000000 deadbeef",
            ),
            buffer.array(),
        )
    }

    @Test
    fun `RET_UNLINK reports ECONNRESET`() {
        assertArrayEquals(
            hex("00000004 00000009 00000000 00000000 00000000 ffffff98") + ByteArray(24),
            UsbIpWire.encodeRetUnlink(9, UsbIpWire.ECONNRESET),
        )
    }

    @Test
    fun `garbage commands are rejected`() {
        val tail = ByteArray(24)
        val negativeLength = hex("00000001 00000001 0 0000000 00000000 00000002 0 0000000 80000000")
        assertThrows(UsbIpProtocolException::class.java) {
            UsbIpWire.decodeCommand(hex("01118003 00000001 00000000 00000000 00000000 00000000") + tail)
        }
        assertThrows(UsbIpProtocolException::class.java) {
            UsbIpWire.decodeCommand(negativeLength + ByteArray(20))
        }
        assertThrows(UsbIpProtocolException::class.java) {
            UsbIpWire.decodeCommand(hex("00000001 00000001 00000000 00000002 00000001 00000000") + tail)
        }
        assertThrows(UsbIpProtocolException::class.java) {
            UsbIpWire.decodeCommand(hex("00000001 00000001 00000000 00000001 00000081 00000000") + tail)
        }
    }

    @Test
    fun `end of stream is clean only between messages`() {
        assertFalse(UsbIpWire.readFullyOrEof(ByteArrayInputStream(ByteArray(0)), ByteArray(8)))
        assertThrows(EOFException::class.java) {
            UsbIpWire.readFullyOrEof(ByteArrayInputStream(ByteArray(3)), ByteArray(8))
        }
    }

    private fun padded(text: String, size: Int) = text.toByteArray().copyOf(size)

    private fun hex(text: String): ByteArray =
        text.replace(" ", "").chunked(2).map { it.toInt(16).toByte() }.toByteArray()
}
