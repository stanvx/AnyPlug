package com.anyplug.tv.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.anyplug.pairing.PairingActions
import com.anyplug.pairing.PairingState
import com.anyplug.pairing.PairingText
import com.anyplug.pairing.Peer

/** Who may use the shared device. Every control is a button, for the remote. */
@Composable
internal fun TvPairedComputers(state: PairingState, actions: PairingActions) {
    var toRemove by remember { mutableStateOf<Peer?>(null) }
    var warn by remember { mutableStateOf(false) }

    TvSectionHeader(PairingText.CLIENTS_TITLE)
    Spacer(modifier = Modifier.height(16.dp))

    TvFocusGroup {
        // The same button stays in place while the code comes and goes, so that
        // the focus is not lost.
        TvDeviceCard(
            title = state.code?.let { "Pairing code" } ?: "Pair a computer",
            subtitle = when {
                state.code != null -> PairingText.CODE_HELP
                state.justPaired != null -> "Paired with ${state.justPaired}."
                state.clients.isEmpty() -> PairingText.NO_CLIENTS
                else -> "Only paired computers can use what you share."
            },
            actionLabel = if (state.code != null) "Cancel pairing" else "Show code",
            onAction = if (state.code != null) actions.hideCode else actions.showCode,
        )
        state.code?.let { code ->
            Column(
                modifier = Modifier.fillMaxWidth().padding(24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(
                    text = code,
                    style = MaterialTheme.typography.displayMedium,
                    fontFamily = FontFamily.Monospace,
                    color = MaterialTheme.colorScheme.onBackground,
                    maxLines = 1,
                )
            }
        }

        state.clients.forEach { client ->
            TvDeviceCard(
                title = client.name,
                subtitle = "Key ${client.key.fingerprint}",
                actionLabel = "Remove",
                onAction = { toRemove = client },
                isDestructive = true,
            )
        }

        TvDeviceCard(
            title = PairingText.ALLOW_TITLE,
            subtitle = if (state.allowUnpaired) PairingText.ALLOW_ON else PairingText.ALLOW_OFF,
            actionLabel = if (state.allowUnpaired) "Turn off" else "Turn on",
            onAction = {
                if (state.allowUnpaired) actions.setAllowUnpaired(false) else warn = true
            },
            isDestructive = !state.allowUnpaired,
        )
    }

    if (warn) {
        TvConfirmDialog(
            title = PairingText.WARNING_TITLE,
            text = PairingText.WARNING,
            action = "Allow everyone",
            onConfirm = { actions.setAllowUnpaired(true) },
            onDismiss = { warn = false },
        )
    }
    toRemove?.let { client ->
        TvConfirmDialog(
            title = PairingText.removeTitle(client),
            text = PairingText.REMOVE_CLIENT,
            action = "Remove",
            onConfirm = { actions.removeClient(client) },
            onDismiss = { toRemove = null },
        )
    }
}

/** Servers this TV can use, and pairing with a new one. */
@Composable
internal fun TvPairedServers(state: PairingState, actions: PairingActions) {
    var toRemove by remember { mutableStateOf<Peer?>(null) }

    TvSectionHeader("Pair With a Server")
    Spacer(modifier = Modifier.height(16.dp))

    TvPairingInput(actions.pairWithServer)

    TvFocusGroup {
        state.servers.forEach { server ->
            TvDeviceCard(
                title = server.name,
                subtitle = server.addresses.firstOrNull() ?: "Key ${server.key.fingerprint}",
                actionLabel = "Remove",
                onAction = { toRemove = server },
                isDestructive = true,
            )
        }
    }

    toRemove?.let { server ->
        TvConfirmDialog(
            title = PairingText.removeTitle(server),
            text = PairingText.REMOVE_SERVER,
            action = "Remove",
            onConfirm = { actions.removeServer(server) },
            onDismiss = { toRemove = null },
        )
    }
}

@Composable
private fun TvPairingInput(onPair: (address: String, code: String) -> Unit) {
    var address by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }

    TvCard {
        Column(modifier = Modifier.fillMaxWidth().padding(24.dp)) {
            Text(PairingText.SERVER_HELP, style = MaterialTheme.typography.bodyLarge)
            Spacer(modifier = Modifier.height(16.dp))
            TvTextField("Server (host:port)", "192.168.1.100", address) { address = it }
            Spacer(modifier = Modifier.height(16.dp))
            TvTextField("Pairing code", "7K2M-Q9XD-4HVT", code) { code = it }
            Spacer(modifier = Modifier.height(20.dp))
            TvButton(
                label = "Pair with server",
                onClick = {
                    if (address.isNotBlank() && code.isNotBlank()) onPair(address, code)
                },
                modifier = Modifier.align(Alignment.End),
            )
        }
    }
}

@Composable
private fun TvTextField(
    label: String,
    example: String,
    value: String,
    onChange: (String) -> Unit,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        label = { Text(label, style = MaterialTheme.typography.bodyLarge) },
        placeholder = { Text(example) },
        singleLine = true,
        textStyle = MaterialTheme.typography.bodyLarge,
        modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp),
    )
}

@Composable
private fun TvConfirmDialog(
    title: String,
    text: String,
    action: String,
    onConfirm: () -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = { Text(text) },
        confirmButton = {
            TextButton(onClick = {
                onDismiss()
                onConfirm()
            }) { Text(action, color = MaterialTheme.colorScheme.error) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
