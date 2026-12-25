package com.anyplug.pairing

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.io.File
import java.io.IOException

/** What the screens show about pairing. */
data class PairingState(
    /** The code to enter on the other computer, while it is valid. */
    val code: String? = null,
    /** Name of the computer that has just used the code. */
    val justPaired: String? = null,
    val clients: List<Peer> = emptyList(),
    val servers: List<Peer> = emptyList(),
    val allowUnpaired: Boolean = false,
)

/**
 * Pairing as the user controls it. Files and handshakes stay off the main
 * thread: every function returns at once, and [state] follows.
 *
 * @param directory see [PairingStore]
 * @param onAccessChanged somebody may no longer be allowed to use the device
 * @param onError has a message for the user
 */
class PairingController(
    private val directory: File,
    private val ownName: String,
    private val scope: CoroutineScope,
    private val onAccessChanged: () -> Unit = {},
    private val onError: (String) -> Unit = {},
    private val log: (String) -> Unit = {},
) {
    val store = PairingStore(directory)
    private val window = PairingWindow()
    private val openMarker = File(directory, "allow-unpaired")
    private var codeJob: Job? = null

    // Read by the threads that serve clients.
    @Volatile
    private var allowUnpaired = false

    private val _state = MutableStateFlow(PairingState())
    val state: StateFlow<PairingState> = _state.asStateFlow()

    val access: ClientAccess = PairedAccess(
        store,
        window,
        ownName,
        allowUnpaired = { allowUnpaired },
        onPaired = { client ->
            _state.update { it.copy(code = null, justPaired = client.name) }
            refresh()
        },
        log = log,
    )

    init {
        allowUnpaired = openMarker.exists()
        run { refresh() }
    }

    /** Show a new code. It works once and for [PairingWindow.LIFETIME_MS]. */
    fun openPairing() {
        codeJob?.cancel()
        codeJob = run {
            val code = window.open()
            _state.update { it.copy(code = code.text, justPaired = null) }
            // Used, expired, or guessed at too often.
            while (window.isOpen) delay(500)
            _state.update { if (it.code == code.text) it.copy(code = null) else it }
        }
    }

    fun closePairing() {
        codeJob?.cancel()
        window.close()
        _state.update { it.copy(code = null, justPaired = null) }
    }

    fun removeClient(client: Peer) {
        run {
            store.removeClient(client.key)
            refresh()
            onAccessChanged()
        }
    }

    fun setAllowUnpaired(allow: Boolean) {
        run {
            if (allow) {
                directory.mkdirs()
                openMarker.createNewFile()
            } else if (openMarker.exists() && !openMarker.delete()) {
                throw IOException("Could not save the setting.")
            }
            allowUnpaired = allow
            refresh()
            onAccessChanged()
        }
    }

    fun removeServer(server: Peer) {
        run {
            store.removeServer(server.key)
            refresh()
        }
    }

    /** The server at [address] has proven that it is the one with this key. */
    fun recordServer(key: PublicKey, address: String) {
        run {
            store.recordAddress(key, address)
            refresh()
        }
    }

    /** For changes that were made to [store] directly. */
    fun refresh() {
        val (clients, servers) = store.clients to store.servers
        _state.update {
            it.copy(clients = clients, servers = servers, allowUnpaired = allowUnpaired)
        }
    }

    private fun run(block: suspend () -> Unit): Job = scope.launch(Dispatchers.IO) {
        try {
            block()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            log("pairing: $e")
            onError(e.message ?: "The pairing could not be changed.")
        }
    }
}
