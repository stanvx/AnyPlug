package com.anyplug.pairing

import java.io.InputStream
import java.io.OutputStream

/** Decides which computers may use the device that is shared. */
interface ClientAccess {
    /** [key] is null for a computer that did not say who it is. */
    fun isAllowed(key: PublicKey?): Boolean

    /** Serve a session request. Null if the client was refused. */
    fun openSession(input: InputStream, output: OutputStream): SecureConnection?

    /** Serve an attempt to pair. */
    fun pair(input: InputStream, output: OutputStream)
}

/** Lets paired computers in, and others only if [allowUnpaired] says so. */
class PairedAccess(
    private val store: PairingStore,
    private val window: PairingWindow,
    private val ownName: String,
    private val allowUnpaired: () -> Boolean,
    private val onPaired: (Peer) -> Unit = {},
    private val log: (String) -> Unit = {},
) : ClientAccess {
    override fun isAllowed(key: PublicKey?): Boolean =
        if (key == null) allowUnpaired() else store.isClient(key)

    override fun openSession(input: InputStream, output: OutputStream): SecureConnection? =
        acceptSession(input, output, store.identity, store::isClient)

    override fun pair(input: InputStream, output: OutputStream) {
        val client = acceptPairing(input, output, store.identity, window, ownName) {
            store.addClient(it.key, it.name)
        }
        if (client == null) {
            log("a computer tried to pair without a valid code")
        } else {
            log("paired with ${client.name} (${client.key.fingerprint})")
            onPaired(client)
        }
    }
}
