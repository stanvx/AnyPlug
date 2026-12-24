package com.anyplug

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import com.anyplug.model.LocalUsbDevice

/**
 * UsbManager extension — find a [UsbDevice] by its [LocalUsbDevice] model.
 */
fun UsbManager.findDevice(model: LocalUsbDevice): UsbDevice? =
    deviceList.entries.firstOrNull { (_, d) ->
        d.vendorId == model.vid && d.productId == model.pid
    }?.value

/**
 * UsbManager extension — enumerate attached devices into [LocalUsbDevice] models.
 * Includes the USB class code for mass-storage warnings.
 */
fun UsbManager.attachedDevices(): List<LocalUsbDevice> =
    deviceList.values.map { device ->
        LocalUsbDevice(
            name = device.productName ?: "USB Device ${device.deviceId}",
            vid = device.vendorId,
            pid = device.productId,
            deviceClass = device.deviceClass,
        )
    }

/** The device a USB broadcast is about. */
fun Intent.usbDeviceExtra(): UsbDevice? =
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        getParcelableExtra(UsbManager.EXTRA_DEVICE, UsbDevice::class.java)
    } else {
        @Suppress("DEPRECATION")
        getParcelableExtra<UsbDevice>(UsbManager.EXTRA_DEVICE)
    }

/**
 * Convenience accessor for the system USB service.
 */
val Context.usbManager: UsbManager
    get() = getSystemService(Context.USB_SERVICE) as UsbManager

/**
 * Register a [BroadcastReceiver] for the given [action] with the correct
 * RECEIVER_NOT_EXPORTED flag on API 33+.
 */
fun Context.registerReceiverSafely(
    receiver: BroadcastReceiver,
    action: String,
) {
    val filter = IntentFilter(action)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
    } else {
        registerReceiver(receiver, filter)
    }
}

/**
 * Result of parsing a "host:port" string.
 */
data class HostPort(val host: String, val port: Int = 3240)

/**
 * Parse a "host:port" string into [HostPort], defaulting to 3240 when
 * no port is provided or the port portion is unparseable or out of range.
 *
 * Out-of-range or unparseable ports are clamped to 3240 rather than
 * throwing — call sites should treat the returned port as a hint and
 * validate again before opening a socket.
 *
 * An IPv6 address needs brackets to have a port, as in `[fd7a::1]:3240`.
 */
fun parseHostPort(input: String): HostPort {
    val text = input.trim()
    val (host, portText) = when {
        text.startsWith("[") ->
            text.substring(1).substringBefore("]") to text.substringAfter("]:", "")
        text.count { it == ':' } > 1 -> text to ""
        else -> text.substringBefore(":") to text.substringAfter(":", "")
    }
    val port = portText.toIntOrNull()?.takeIf { it in 1..65535 } ?: 3240
    return HostPort(host = host.ifEmpty { "127.0.0.1" }, port = port)
}
