package com.anyplug.client

import com.anyplug.pairing.Identity
import com.anyplug.pairing.Peer
import com.anyplug.pairing.PublicKey
import com.anyplug.pairing.identityFromHex
import com.anyplug.pairing.toHex
import java.io.BufferedReader
import java.io.IOException

/**
 * What [VhciAttachMain] is asked to do. It goes through the standard input of
 * the helper, where other apps cannot see it, unlike its command line. It has
 * the private key of this device.
 */
internal class HelperRequest(
    val host: String,
    val port: Int,
    val busId: String,
    val identity: Identity,
    val servers: List<Peer>,
) {
    fun encode(): String {
        val peers = servers.map { (listOf(it.key.toHex()) + it.addresses).joinToString("\t") }
        val lines = listOf(host, "$port", busId, identity.toHex(), "${peers.size}") + peers
        return lines.joinToString("\n", postfix = "\n")
    }

    companion object {
        fun read(input: BufferedReader): HelperRequest {
            fun line() = input.readLine() ?: throw IOException("the request is incomplete")
            fun damaged(): Nothing = throw IOException("the request is damaged")
            return HelperRequest(
                host = line(),
                port = line().toIntOrNull() ?: damaged(),
                busId = line(),
                identity = identityFromHex(line()) ?: damaged(),
                servers = List(line().toIntOrNull() ?: damaged()) {
                    val fields = line().split('\t')
                    Peer(PublicKey.fromHex(fields[0]) ?: damaged(), "", fields.drop(1))
                },
            )
        }
    }
}
