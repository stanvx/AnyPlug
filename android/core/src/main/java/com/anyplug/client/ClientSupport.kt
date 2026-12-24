package com.anyplug.client

import java.io.File

/**
 * Whether this device can use USB devices shared by others.
 *
 * Android has no API for presenting a remote USB device to the system. The
 * only route is the kernel's vhci_hcd driver, which needs root to operate and
 * which most phone and TV kernels are built without.
 */
enum class ClientSupport(val canConnect: Boolean, val title: String, val message: String) {
    SHARE_ONLY(
        canConnect = false,
        title = "This device can share, but not connect",
        message = "It can share its own USB devices, but it cannot use remote ones. Android " +
            "allows that only on rooted devices whose kernel has the vhci_hcd driver. " +
            "Connect from a Linux or Windows computer instead.",
    ),
    ROOTED(
        canConnect = true,
        title = "Connecting is experimental on this device",
        message = "Using a remote USB device needs root access and a kernel with the vhci_hcd " +
            "driver. AnyPlug checks for both when you connect.",
    ),
    ;

    companion object {
        /**
         * Look for an `su` command without running it, so nothing prompts the
         * user before they choose to connect. The driver cannot be checked at
         * this point, because SELinux hides it from ordinary apps.
         */
        fun detect(): ClientSupport {
            val path = System.getenv("PATH").orEmpty().split(':').filter { it.isNotEmpty() }
            val found = (path + EXTRA_DIRS).any { File(it, "su").exists() }
            return if (found) ROOTED else SHARE_ONLY
        }

        private val EXTRA_DIRS = listOf("/system/bin", "/system/xbin", "/sbin", "/su/bin")
    }
}
