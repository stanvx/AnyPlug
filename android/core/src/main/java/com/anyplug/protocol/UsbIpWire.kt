package com.anyplug.protocol

import java.io.EOFException
import java.io.InputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Thrown when a peer sends bytes that cannot be USB/IP. The stream is unusable afterwards. */
class UsbIpProtocolException(message: String) : java.io.IOException(message)

/**
 * Codec for the USB/IP 1.1.1 wire format spoken by the Linux kernel
 * (`usbip-host`, `vhci-hcd`), usbip-utils and usbip-win2.
 *
 * Everything is big-endian. This file has no Android imports so it can be
 * covered by plain JVM tests.
 */
object UsbIpWire {
    const val VERSION = 0x0111
    const val DEFAULT_PORT = 3240

    // Operation codes used before a device is imported.
    const val OP_REQ_IMPORT = 0x8003
    const val OP_REP_IMPORT = 0x0003
    const val OP_REQ_DEVLIST = 0x8005
    const val OP_REP_DEVLIST = 0x0005

    // AnyPlug's extension, see PROTOCOL.md, section 5.
    const val OP_REQ_SESSION = 0x8F02
    const val OP_REP_SESSION = 0x0F02
    const val OP_REQ_PAIR = 0x8F03
    const val OP_REP_PAIR = 0x0F03

    // Operation status values, from usbip-utils `usbip_common.h`.
    const val ST_OK = 0
    const val ST_NA = 1
    const val ST_DEV_BUSY = 2
    const val ST_DEV_ERR = 3
    const val ST_NODEV = 4
    const val ST_ERROR = 5

    // Commands used after a device is imported.
    const val CMD_SUBMIT = 1
    const val CMD_UNLINK = 2
    const val RET_SUBMIT = 3
    const val RET_UNLINK = 4

    const val DIR_OUT = 0
    const val DIR_IN = 1

    // `enum usb_device_speed`
    const val SPEED_LOW = 1
    const val SPEED_FULL = 2
    const val SPEED_HIGH = 3
    const val SPEED_SUPER = 5

    // URB transfer flags that matter to a server.
    const val URB_SHORT_NOT_OK = 0x0001
    const val URB_ZERO_PACKET = 0x0040

    // Linux errno values, negated as they appear in URB status fields.
    const val ENOMEM = -12
    const val EINVAL = -22
    const val EPIPE = -32
    const val EPROTO = -71
    const val EMSGSIZE = -90
    const val ECONNRESET = -104
    const val ESHUTDOWN = -108
    const val ETIMEDOUT = -110
    const val EREMOTEIO = -121

    const val OP_COMMON_SIZE = 8
    const val BUSID_SIZE = 32
    const val PATH_SIZE = 256
    const val DEVICE_RECORD_SIZE = 312
    const val INTERFACE_RECORD_SIZE = 4
    const val MAX_DEVICES = 256
    const val HEADER_SIZE = 48
    const val ISO_DESCRIPTOR_SIZE = 16

    /** Same bound as `USBIP_MAX_ISO_PACKETS` in the kernel. */
    const val MAX_ISO_PACKETS = 1024

    /** A length above this is treated as garbage rather than as a transfer. */
    const val MAX_WIRE_TRANSFER = 16 * 1024 * 1024

    data class OpCommon(val version: Int, val code: Int, val status: Int)

    data class DeviceRecord(
        val path: String,
        val busId: String,
        val busNum: Int,
        val devNum: Int,
        val speed: Int,
        val vendorId: Int,
        val productId: Int,
        val bcdDevice: Int,
        val deviceClass: Int,
        val deviceSubclass: Int,
        val deviceProtocol: Int,
        val configurationValue: Int,
        val numConfigurations: Int,
        val numInterfaces: Int,
    ) {
        /** The identifier URB headers use for this device. */
        val devId: Int get() = (busNum shl 16) or devNum
    }

    data class InterfaceRecord(
        val interfaceClass: Int,
        val interfaceSubclass: Int,
        val interfaceProtocol: Int,
    )

    data class ExportedDevice(
        val record: DeviceRecord,
        val interfaces: List<InterfaceRecord>,
    ) {
        init {
            require(record.numInterfaces == interfaces.size) {
                "bNumInterfaces must match the interface records that follow"
            }
        }
    }

    /** A decoded 48-byte command header. */
    sealed interface Command {
        val seqnum: Int
    }

    class Submit(
        override val seqnum: Int,
        val devId: Int,
        val direction: Int,
        val endpoint: Int,
        val transferFlags: Int,
        val length: Int,
        val startFrame: Int,
        val numberOfPackets: Int,
        val interval: Int,
        val setup: ByteArray,
    ) : Command {
        val isIn: Boolean get() = direction == DIR_IN
    }

    data class Unlink(
        override val seqnum: Int,
        val devId: Int,
        val targetSeqnum: Int,
    ) : Command

    // ---- Operation phase ------------------------------------------------

    fun encodeOpCommon(code: Int, status: Int = ST_OK): ByteArray =
        buffer(OP_COMMON_SIZE).putOpCommon(code, status).array()

    fun decodeOpCommon(bytes: ByteArray): OpCommon {
        val buf = wrap(bytes, OP_COMMON_SIZE)
        return OpCommon(
            version = buf.short.toInt() and 0xFFFF,
            code = buf.short.toInt() and 0xFFFF,
            status = buf.int,
        )
    }

    fun encodeImportRequest(busId: String): ByteArray =
        buffer(OP_COMMON_SIZE + BUSID_SIZE)
            .putOpCommon(OP_REQ_IMPORT, ST_OK)
            .putPadded(busId, BUSID_SIZE)
            .array()

    fun decodeBusId(bytes: ByteArray): String = wrap(bytes, BUSID_SIZE).getPadded(BUSID_SIZE)

    fun encodeDeviceListReply(devices: List<ExportedDevice>): ByteArray {
        val size = OP_COMMON_SIZE + 4 +
            devices.sumOf { DEVICE_RECORD_SIZE + 4 * it.interfaces.size }
        val buf = buffer(size).putOpCommon(OP_REP_DEVLIST, ST_OK)
        buf.putInt(devices.size)
        for (device in devices) {
            buf.putDeviceRecord(device.record)
            for (iface in device.interfaces) {
                buf.put(iface.interfaceClass.toByte())
                buf.put(iface.interfaceSubclass.toByte())
                buf.put(iface.interfaceProtocol.toByte())
                buf.put(0.toByte())
            }
        }
        return buf.array()
    }

    /** Read what follows the header of a device list reply. */
    fun readDeviceList(input: InputStream): List<DeviceRecord> {
        val count = wrap(readExactly(input, 4), 4).int
        if (count !in 0..MAX_DEVICES) throw UsbIpProtocolException("bad device count $count")
        return List(count) {
            decodeDeviceRecord(readExactly(input, DEVICE_RECORD_SIZE)).also { record ->
                readExactly(input, INTERFACE_RECORD_SIZE * record.numInterfaces)
            }
        }
    }

    /** A successful import reply. The device record is the last thing sent; no descriptors. */
    fun encodeImportReply(record: DeviceRecord): ByteArray =
        buffer(OP_COMMON_SIZE + DEVICE_RECORD_SIZE)
            .putOpCommon(OP_REP_IMPORT, ST_OK)
            .putDeviceRecord(record)
            .array()

    /** A refused import is the bare 8-byte header. */
    fun encodeImportError(status: Int): ByteArray {
        require(status != ST_OK) { "an error reply needs a non-zero status" }
        return encodeOpCommon(OP_REP_IMPORT, status)
    }

    fun decodeDeviceRecord(bytes: ByteArray): DeviceRecord {
        val buf = wrap(bytes, DEVICE_RECORD_SIZE)
        return DeviceRecord(
            path = buf.getPadded(PATH_SIZE),
            busId = buf.getPadded(BUSID_SIZE),
            busNum = buf.int,
            devNum = buf.int,
            speed = buf.int,
            vendorId = buf.short.toInt() and 0xFFFF,
            productId = buf.short.toInt() and 0xFFFF,
            bcdDevice = buf.short.toInt() and 0xFFFF,
            deviceClass = buf.get().toInt() and 0xFF,
            deviceSubclass = buf.get().toInt() and 0xFF,
            deviceProtocol = buf.get().toInt() and 0xFF,
            configurationValue = buf.get().toInt() and 0xFF,
            numConfigurations = buf.get().toInt() and 0xFF,
            numInterfaces = buf.get().toInt() and 0xFF,
        )
    }

    // ---- URB phase ------------------------------------------------------

    fun decodeCommand(header: ByteArray): Command {
        val buf = wrap(header, HEADER_SIZE)
        val command = buf.int
        val seqnum = buf.int
        val devId = buf.int
        val direction = buf.int
        val endpoint = buf.int
        return when (command) {
            CMD_SUBMIT -> {
                val flags = buf.int
                val length = buf.int
                val startFrame = buf.int
                val packets = buf.int
                val interval = buf.int
                val setup = ByteArray(8).also { buf.get(it) }
                if (direction != DIR_OUT && direction != DIR_IN) {
                    throw UsbIpProtocolException("bad direction $direction")
                }
                if (endpoint !in 0..15) throw UsbIpProtocolException("bad endpoint $endpoint")
                if (length !in 0..MAX_WIRE_TRANSFER) {
                    throw UsbIpProtocolException("bad transfer length $length")
                }
                if (packets > MAX_ISO_PACKETS) {
                    throw UsbIpProtocolException("bad packet count $packets")
                }
                Submit(
                    seqnum, devId, direction, endpoint, flags, length,
                    startFrame, packets, interval, setup,
                )
            }
            CMD_UNLINK -> Unlink(seqnum, devId, targetSeqnum = buf.int)
            else -> throw UsbIpProtocolException("unknown command 0x${command.toString(16)}")
        }
    }

    /**
     * Allocate a RET_SUBMIT message with room for [payloadSize] bytes of IN
     * data. The returned buffer is positioned where the payload starts, so
     * header and data can go out in a single write.
     */
    fun beginRetSubmit(
        seqnum: Int,
        status: Int,
        actualLength: Int,
        payloadSize: Int = 0,
    ): ByteBuffer {
        val buf = buffer(HEADER_SIZE + payloadSize)
        buf.putReplyBasic(RET_SUBMIT, seqnum)
        buf.putInt(status)
        buf.putInt(actualLength)
        // start_frame, number_of_packets, error_count and padding stay zero.
        return buf.window(HEADER_SIZE, HEADER_SIZE + payloadSize)
    }

    fun encodeRetUnlink(seqnum: Int, status: Int): ByteArray =
        buffer(HEADER_SIZE).putReplyBasic(RET_UNLINK, seqnum).putInt(status).array()

    // ---- Stream helpers -------------------------------------------------

    /** Fill [into]. Returns false on a clean end of stream before the first byte. */
    fun readFullyOrEof(input: InputStream, into: ByteArray): Boolean {
        var offset = 0
        while (offset < into.size) {
            val n = input.read(into, offset, into.size - offset)
            if (n < 0) {
                if (offset == 0) return false
                throw EOFException("stream ended after $offset of ${into.size} bytes")
            }
            offset += n
        }
        return true
    }

    fun readExactly(input: InputStream, size: Int): ByteArray {
        val bytes = ByteArray(size)
        if (size > 0 && !readFullyOrEof(input, bytes)) {
            throw EOFException("stream ended before $size bytes")
        }
        return bytes
    }

    // ---- Internals ------------------------------------------------------

    private fun buffer(size: Int): ByteBuffer =
        ByteBuffer.allocate(size).order(ByteOrder.BIG_ENDIAN)

    private fun wrap(bytes: ByteArray, expected: Int): ByteBuffer {
        require(bytes.size == expected) { "expected $expected bytes, got ${bytes.size}" }
        return ByteBuffer.wrap(bytes).order(ByteOrder.BIG_ENDIAN)
    }

    private fun ByteBuffer.putOpCommon(code: Int, status: Int): ByteBuffer {
        putShort(VERSION.toShort())
        putShort(code.toShort())
        putInt(status)
        return this
    }

    /** Replies leave devid, direction and ep at zero, as the kernel stub does. */
    private fun ByteBuffer.putReplyBasic(command: Int, seqnum: Int): ByteBuffer {
        putInt(command)
        putInt(seqnum)
        putInt(0)
        putInt(0)
        putInt(0)
        return this
    }

    private fun ByteBuffer.putDeviceRecord(r: DeviceRecord): ByteBuffer {
        putPadded(r.path, PATH_SIZE)
        putPadded(r.busId, BUSID_SIZE)
        putInt(r.busNum)
        putInt(r.devNum)
        putInt(r.speed)
        putShort(r.vendorId.toShort())
        putShort(r.productId.toShort())
        putShort(r.bcdDevice.toShort())
        put(r.deviceClass.toByte())
        put(r.deviceSubclass.toByte())
        put(r.deviceProtocol.toByte())
        put(r.configurationValue.toByte())
        put(r.numConfigurations.toByte())
        put(r.numInterfaces.toByte())
        return this
    }

    /** NUL-padded, and always NUL-terminated because C peers treat it as a string. */
    private fun ByteBuffer.putPadded(text: String, size: Int): ByteBuffer {
        val bytes = text.toByteArray(Charsets.UTF_8)
        require(bytes.size < size) { "'$text' does not fit in $size bytes" }
        put(bytes.copyOf(size))
        return this
    }

    private fun ByteBuffer.getPadded(size: Int): String {
        val bytes = ByteArray(size).also { get(it) }
        val end = bytes.indexOf(0.toByte()).let { if (it < 0) size else it }
        return String(bytes, 0, end, Charsets.UTF_8)
    }
}
