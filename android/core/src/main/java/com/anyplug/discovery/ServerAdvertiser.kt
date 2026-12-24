package com.anyplug.discovery

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.util.Log

/**
 * Advertises the shared device on the local network with Android's own mDNS
 * service, so that other computers find it. [AdvertisedService] says what they
 * can read.
 */
class ServerAdvertiser(context: Context) {
    private val nsdManager = context.getSystemService(Context.NSD_SERVICE) as? NsdManager
    private var listener: NsdManager.RegistrationListener? = null

    /** Replaces an earlier advertisement. */
    @Synchronized
    fun register(
        deviceName: String,
        vid: Int,
        pid: Int,
        busId: String,
        allowUnpaired: Boolean,
        port: Int = 3240,
    ) {
        unregister()
        val service = NsdServiceInfo().apply {
            serviceName = "AnyPlug-${Build.MODEL.take(16).trim()}"
            serviceType = AdvertisedService.TYPE
            setPort(port)
            AdvertisedService.txtRecord(allowUnpaired, deviceName, vid, pid, busId)
                .forEach { (key, value) -> setAttribute(key, value) }
        }
        val registration = LoggingListener()
        try {
            nsdManager?.registerService(service, NsdManager.PROTOCOL_DNS_SD, registration)
            listener = registration
        } catch (e: Exception) {
            // Clients can still connect by address.
            Log.e(TAG, "Failed to register mDNS service with NsdManager", e)
        }
    }

    @Synchronized
    fun unregister() {
        val current = listener ?: return
        listener = null
        try {
            nsdManager?.unregisterService(current)
        } catch (e: Exception) {
            // Among others if the registration has failed.
            Log.w(TAG, "Failed to unregister mDNS service", e)
        }
    }

    private class LoggingListener : NsdManager.RegistrationListener {
        override fun onServiceRegistered(info: NsdServiceInfo) {
            Log.i(TAG, "mDNS service registered: ${info.serviceName}")
        }

        override fun onRegistrationFailed(info: NsdServiceInfo, errorCode: Int) {
            Log.e(TAG, "mDNS registration failed: errorCode=$errorCode")
        }

        override fun onServiceUnregistered(info: NsdServiceInfo) {
            Log.i(TAG, "mDNS service unregistered: ${info.serviceName}")
        }

        override fun onUnregistrationFailed(info: NsdServiceInfo, errorCode: Int) {
            Log.e(TAG, "mDNS unregistration failed: errorCode=$errorCode")
        }
    }

    private companion object {
        const val TAG = "ServerAdvertiser"
    }
}
