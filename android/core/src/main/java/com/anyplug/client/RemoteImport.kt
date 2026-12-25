package com.anyplug.client

import com.anyplug.protocol.UsbIpWire
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream

/**
 * Ask a USB/IP server for [busId] on a fresh connection.
 *
 * Reads exactly the reply and nothing beyond it, because without encryption the
 * kernel takes over the socket from there.
 */
fun importRemoteDevice(
    input: InputStream,
    output: OutputStream,
    busId: String,
): UsbIpWire.DeviceRecord {
    output.write(UsbIpWire.encodeImportRequest(busId))
    output.flush()
    val reply = UsbIpWire.decodeOpCommon(UsbIpWire.readExactly(input, UsbIpWire.OP_COMMON_SIZE))
    if (reply.code != UsbIpWire.OP_REP_IMPORT) {
        throw IOException("The server does not speak USB/IP (reply 0x${reply.code.toString(16)}).")
    }
    when (reply.status) {
        UsbIpWire.ST_OK -> Unit
        UsbIpWire.ST_DEV_BUSY -> throw IOException("USB device $busId is in use by another computer.")
        UsbIpWire.ST_NA -> throw IOException(ServerLink.PAIR_FIRST)
        UsbIpWire.ST_NODEV ->
            throw IOException("The server is not sharing a USB device with bus ID $busId.")
        else -> throw IOException("The server refused USB device $busId (status ${reply.status}).")
    }
    val record = UsbIpWire.decodeDeviceRecord(
        UsbIpWire.readExactly(input, UsbIpWire.DEVICE_RECORD_SIZE),
    )
    if (record.busId != busId) {
        throw IOException("The server offered ${record.busId} instead of $busId.")
    }
    return record
}
