package com.anyplug.pairing

import com.anyplug.AnyPlugService
import com.anyplug.parseHostPort

/** What the pairing part of the screens on phone and TV can do. */
class PairingActions(
    val showCode: () -> Unit,
    val hideCode: () -> Unit,
    val removeClient: (Peer) -> Unit,
    val setAllowUnpaired: (Boolean) -> Unit,
    val pairWithServer: (address: String, code: String) -> Unit,
    val removeServer: (Peer) -> Unit,
) {
    companion object {
        /**
         * @param service looked up at each use, because it comes and goes
         * @param onPaired gets the name of a server that we have paired with
         */
        fun of(service: () -> AnyPlugService?, onPaired: (String) -> Unit) = PairingActions(
            showCode = { service()?.pairing?.openPairing() },
            hideCode = { service()?.pairing?.closePairing() },
            removeClient = { service()?.pairing?.removeClient(it) },
            setAllowUnpaired = { service()?.pairing?.setAllowUnpaired(it) },
            pairWithServer = { address, code ->
                val (host, port) = parseHostPort(address)
                service()?.pairWithServer(host, port, code, onPaired)
            },
            removeServer = { service()?.pairing?.removeServer(it) },
        )

        /** For previews and tests. */
        val NONE = PairingActions({}, {}, {}, {}, { _, _ -> }, {})
    }
}

/** The same words on phone and TV. */
object PairingText {
    const val CLIENTS_TITLE = "Paired Computers"
    const val NO_CLIENTS =
        "Only paired computers can use what you share. No computer is paired yet."
    const val CODE_HELP = "Enter this code on the other computer within five minutes. It works once."
    const val ALLOW_TITLE = "Allow computers that are not paired"
    const val ALLOW_OFF = "Off. Only paired computers can connect, and the connection is encrypted."
    const val ALLOW_ON =
        "On. Anyone who can reach this device over the network can use the shared USB device."
    const val WARNING_TITLE = "Allow Everyone on the Network?"
    const val WARNING =
        "Computers that are not paired connect without a password and without encryption. " +
            "Anyone on the same network can then control the shared USB device and read what it " +
            "sends, such as what is typed on a keyboard or stored on a drive.\n\n" +
            "Use this only on a network you trust, for programs that cannot pair."
    const val SERVER_HELP =
        "Show a pairing code on the computer that has the USB device, and enter it here."

    fun removeTitle(peer: Peer) = "Remove ${peer.name}?"
    const val REMOVE_CLIENT =
        "It is disconnected and cannot use this device again until it is paired again."
    const val REMOVE_SERVER = "You need a new code to connect to it again."
}
