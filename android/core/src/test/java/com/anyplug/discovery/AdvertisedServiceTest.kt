package com.anyplug.discovery

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class AdvertisedServiceTest {
    private fun record(allowUnpaired: Boolean, name: String) =
        AdvertisedService.txtRecord(allowUnpaired, name, 0x046D, 0xC261, "1-5")

    @Test
    fun `nothing about the device is public if pairing is required`() {
        assertEquals(mapOf("version" to "1.1.1", "pairing" to "required"), record(false, "Wheel"))
    }

    @Test
    fun `otherwise the format is that of the desktop server`() {
        assertEquals(
            mapOf("version" to "1.1.1", "devices" to "vid=0x046d,pid=0xc261,bus=1-5,n=Wheel  G920"),
            record(true, "Wheel, G920"),
        )
    }

    @Test
    fun `long names fit into an entry`() {
        val devices = record(true, "\u00e9".repeat(300)).getValue("devices")
        assertTrue("devices=$devices".toByteArray().size <= 254)
    }
}
