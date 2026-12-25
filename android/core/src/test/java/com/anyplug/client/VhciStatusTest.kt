package com.anyplug.client

import com.anyplug.protocol.UsbIpWire
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class VhciStatusTest {
    private val modern = """
        hub port sta spd dev      sockfd local_busid
        hs  0000 006 003 00010005 000003 1-1
        hs  0001 004 000 00000000 000000 0-0
        ss  0008 004 000 00000000 000000 0-0
    """.trimIndent()

    private val legacy = """
        prt sta spd bus dev socket           local_busid
        000 006 002 001 005 ffff880036abc000 1-1
        001 004 000 000 000 0000000000000000 0-0
    """.trimIndent()

    @Test
    fun `modern status separates high-speed and SuperSpeed ports`() {
        val ports = parseVhciStatus(modern)
        assertEquals(listOf(0, 1, 8), ports.map { it.number })
        assertEquals(listOf(1), freeVhciPorts(ports, UsbIpWire.SPEED_FULL).map { it.number })
        assertEquals(listOf(8), freeVhciPorts(ports, UsbIpWire.SPEED_SUPER).map { it.number })
    }

    @Test
    fun `legacy status has one kind of port`() {
        val ports = parseVhciStatus(legacy)
        assertEquals(listOf(0, 1), ports.map { it.number })
        assertEquals(listOf(1), freeVhciPorts(ports, UsbIpWire.SPEED_HIGH).map { it.number })
    }

    @Test
    fun `unexpected text yields no ports`() {
        assertTrue(parseVhciStatus("").isEmpty())
        assertTrue(parseVhciStatus("permission denied\n").isEmpty())
    }
}
