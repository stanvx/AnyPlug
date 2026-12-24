package com.anyplug.pairing

import java.io.File
import java.io.FileOutputStream
import java.io.IOException

/** A computer that was paired. */
data class Peer(
    val key: PublicKey,
    val name: String,
    /** Where a server was reached, latest first, as `host:port`. Empty for clients. */
    val addresses: List<String> = emptyList(),
)

/**
 * Keeps the identity and the paired computers in [directory].
 *
 * That has to be private to the app and left out of backups, like
 * `Context.noBackupFilesDir`: a second device with the same identity could not
 * be told apart from this one.
 *
 * The private key is not additionally wrapped with the Android Keystore. Only
 * root can read these files, and root can have the Keystore unwrap a key just
 * as well. The storage of the device is encrypted anyway. On the other hand
 * Keystore implementations lose keys now and then, on TV boxes in particular,
 * and with the key all pairings would be gone.
 */
class PairingStore(private val directory: File) {
    private val lock = Any()
    private var cached: Peers? = null

    private data class Peers(val clients: List<Peer>, val servers: List<Peer>)

    val identity: Identity by lazy {
        synchronized(lock) {
            val file = File(directory, IDENTITY_FILE)
            if (file.exists()) {
                // Never replaced silently: all paired computers would refuse us.
                identityFromHex(file.readText().trim())
                    ?: throw IOException("The key of this device is damaged.")
            } else {
                Identity.generate().also { write(IDENTITY_FILE, it.toHex() + "\n") }
            }
        }
    }

    val clients: List<Peer> get() = synchronized(lock) { peers().clients }
    val servers: List<Peer> get() = synchronized(lock) { peers().servers }

    fun isClient(key: PublicKey): Boolean = clients.any { it.key == key }

    /** Adds a client, or renames it if it is known. */
    fun addClient(key: PublicKey, name: String) = change { peers ->
        peers.copy(clients = peers.clients.filter { it.key != key } + Peer(key, cleanName(name)))
    }

    fun removeClient(key: PublicKey) = change { peers ->
        peers.copy(clients = peers.clients.filter { it.key != key })
    }

    fun addServer(key: PublicKey, name: String, address: String) = change { peers ->
        val known = peers.servers.firstOrNull { it.key == key } ?: Peer(key, "")
        val others = peers.servers.filter { it.key != key }
        moveAddress(peers.copy(servers = others + known.copy(name = cleanName(name))), key, address)
    }

    fun removeServer(key: PublicKey) = change { peers ->
        peers.copy(servers = peers.servers.filter { it.key != key })
    }

    /** From now on [address] belongs to this server and is not used without protection. */
    fun recordAddress(key: PublicKey, address: String) = change { moveAddress(it, key, address) }

    private fun moveAddress(peers: Peers, key: PublicKey, address: String): Peers {
        val moved = peers.servers.map { server ->
            val others = server.addresses - address
            val all = if (server.key == key) listOf(address) + others else others
            server.copy(addresses = all.take(MAX_ADDRESSES))
        }
        return peers.copy(servers = moved)
    }

    private fun change(edit: (Peers) -> Peers) = synchronized(lock) {
        val old = peers()
        val new = edit(old)
        if (new != old) {
            write(PEERS_FILE, format(new))
            cached = new
        }
    }

    private fun peers(): Peers = cached ?: run {
        val file = File(directory, PEERS_FILE)
        val lines = if (file.exists()) file.readLines() else emptyList()
        val read = { role: String -> lines.mapNotNull { parse(it, role) } }
        Peers(clients = read(CLIENT), servers = read(SERVER)).also { cached = it }
    }

    // One line per computer: role, key, name, addresses, separated by tabs.
    // None of them can contain one.
    private fun format(peers: Peers): String {
        val lines = peers.clients.map { CLIENT to it } + peers.servers.map { SERVER to it }
        return lines.joinToString("") { (role, peer) ->
            (listOf(role, peer.key.toHex(), peer.name) + peer.addresses).joinToString("\t") + "\n"
        }
    }

    private fun parse(line: String, role: String): Peer? {
        val fields = line.split('\t')
        if (fields.size < 3 || fields[0] != role) return null
        val key = PublicKey.fromHex(fields[1]) ?: return null
        return Peer(key, fields[2], fields.drop(3))
    }

    /** Replaces a file as a whole, so that a crash leaves either the old or the new one. */
    private fun write(name: String, text: String) {
        directory.mkdirs()
        val temporary = File(directory, "$name.tmp")
        FileOutputStream(temporary).use {
            it.write(text.toByteArray())
            it.fd.sync()
        }
        if (!temporary.renameTo(File(directory, name))) {
            throw IOException("Could not save the paired computers.")
        }
    }

    private companion object {
        const val IDENTITY_FILE = "identity"
        const val PEERS_FILE = "peers"
        const val CLIENT = "client"
        const val SERVER = "server"
        const val MAX_ADDRESSES = 16
    }
}

/** The other side chose this name, and it is shown to people. */
internal fun cleanName(name: String): String {
    val kept = name.trim().filter { it.isLetterOrDigit() || it in " -_.,()'+#" }.take(64)
    return kept.ifBlank { "unnamed" }
}
