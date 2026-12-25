package com.anyplug.client

import com.anyplug.pairing.Identity
import com.anyplug.pairing.Peer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test
import java.io.IOException

class HelperRequestTest {
    @Test
    fun `a request reaches the helper unchanged`() {
        val servers = listOf(
            Peer(Identity.generate().publicKey, "", listOf("desk:3240", "10.0.0.2:3240")),
            Peer(Identity.generate().publicKey, ""),
        )
        val identity = Identity.generate()
        val request = HelperRequest("desk", 3240, "1-1.2", identity, servers)
        val input = (request.encode() + "later\n").reader().buffered()

        val read = HelperRequest.read(input)
        assertEquals(listOf("desk", 3240, "1-1.2"), listOf(read.host, read.port, read.busId))
        assertEquals(identity.publicKey, read.identity.publicKey)
        assertEquals(servers, read.servers)
        assertEquals("later", input.readLine())
    }

    @Test
    fun `a damaged request is an error`() {
        for (bad in listOf("", "desk\n3240\n1-1\n", "desk\nx\n1-1\nkey\n0\n")) {
            assertThrows(IOException::class.java) { HelperRequest.read(bad.reader().buffered()) }
        }
    }
}
