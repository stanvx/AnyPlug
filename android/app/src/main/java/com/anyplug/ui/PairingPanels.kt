package com.anyplug.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.anyplug.pairing.PairingActions
import com.anyplug.pairing.PairingState
import com.anyplug.pairing.PairingText
import com.anyplug.pairing.Peer
import com.anyplug.ui.components.DeviceCard
import com.anyplug.ui.components.EmptyState
import com.anyplug.ui.components.SectionHeader

/** Who may use the shared device. */
@Composable
internal fun PairedComputersPanel(state: PairingState, actions: PairingActions) {
    var toRemove by remember { mutableStateOf<Peer?>(null) }
    var warn by remember { mutableStateOf(false) }

    SectionHeader(PairingText.CLIENTS_TITLE)
    Spacer(modifier = Modifier.height(8.dp))

    if (state.clients.isEmpty()) EmptyState(message = PairingText.NO_CLIENTS)
    state.clients.forEach { client ->
        DeviceCard(
            title = client.name,
            subtitle = "Key ${client.key.fingerprint}",
            actionLabel = "Remove",
            onAction = { toRemove = client },
            modifier = Modifier.padding(vertical = 4.dp),
        )
    }

    Spacer(modifier = Modifier.height(12.dp))

    val code = state.code
    if (code != null) {
        CodeCard(code, actions.hideCode)
    } else {
        state.justPaired?.let {
            Text("Paired with $it.", style = MaterialTheme.typography.bodyLarge)
            Spacer(modifier = Modifier.height(8.dp))
        }
        Button(onClick = actions.showCode, modifier = Modifier.fillMaxWidth()) {
            Text("Pair a computer")
        }
    }

    Spacer(modifier = Modifier.height(16.dp))

    UnpairedSwitch(state.allowUnpaired) { allow ->
        if (allow) warn = true else actions.setAllowUnpaired(false)
    }

    if (warn) {
        ConfirmDialog(
            title = PairingText.WARNING_TITLE,
            text = PairingText.WARNING,
            action = "Allow everyone",
            onConfirm = { actions.setAllowUnpaired(true) },
            onDismiss = { warn = false },
        )
    }
    toRemove?.let { client ->
        ConfirmDialog(
            title = PairingText.removeTitle(client),
            text = PairingText.REMOVE_CLIENT,
            action = "Remove",
            onConfirm = { actions.removeClient(client) },
            onDismiss = { toRemove = null },
        )
    }
}

@Composable
private fun CodeCard(code: String, onHide: () -> Unit) {
    Card(modifier = Modifier.fillMaxWidth()) {
        Column(
            modifier = Modifier.fillMaxWidth().padding(20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(
                text = code,
                style = MaterialTheme.typography.headlineMedium,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
            )
            Spacer(modifier = Modifier.height(8.dp))
            Text(PairingText.CODE_HELP, style = MaterialTheme.typography.bodyMedium)
            TextButton(onClick = onHide) { Text("Cancel pairing") }
        }
    }
}

@Composable
private fun UnpairedSwitch(allowed: Boolean, onChange: (Boolean) -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .toggleable(value = allowed, role = Role.Switch, onValueChange = onChange)
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(PairingText.ALLOW_TITLE, style = MaterialTheme.typography.bodyLarge)
            Text(
                text = if (allowed) PairingText.ALLOW_ON else PairingText.ALLOW_OFF,
                style = MaterialTheme.typography.bodyMedium,
                color = if (allowed) {
                    MaterialTheme.colorScheme.error
                } else {
                    MaterialTheme.colorScheme.onSurfaceVariant
                },
            )
        }
        Spacer(modifier = Modifier.width(16.dp))
        Switch(checked = allowed, onCheckedChange = null)
    }
}

/** Servers this device can use, and pairing with a new one. */
@Composable
internal fun PairedServersPanel(state: PairingState, actions: PairingActions) {
    var toRemove by remember { mutableStateOf<Peer?>(null) }
    var address by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }

    SectionHeader("Pair With a Server")
    Spacer(modifier = Modifier.height(8.dp))
    Text(PairingText.SERVER_HELP, style = MaterialTheme.typography.bodyMedium)
    Spacer(modifier = Modifier.height(8.dp))

    OutlinedTextField(
        value = address,
        onValueChange = { address = it },
        label = { Text("Server address (host:port)") },
        placeholder = { Text("e.g. 192.168.1.100") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )
    Spacer(modifier = Modifier.height(8.dp))
    OutlinedTextField(
        value = code,
        onValueChange = { code = it },
        label = { Text("Pairing code") },
        placeholder = { Text("e.g. 7K2M-Q9XD-4HVT") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )
    Spacer(modifier = Modifier.height(12.dp))
    Button(
        onClick = { actions.pairWithServer(address, code) },
        enabled = address.isNotBlank() && code.isNotBlank(),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Text("Pair with server")
    }

    Spacer(modifier = Modifier.height(12.dp))
    state.servers.forEach { server ->
        DeviceCard(
            title = server.name,
            subtitle = server.addresses.firstOrNull() ?: "Key ${server.key.fingerprint}",
            actionLabel = "Remove",
            onAction = { toRemove = server },
            modifier = Modifier.padding(vertical = 4.dp),
        )
    }

    toRemove?.let { server ->
        ConfirmDialog(
            title = PairingText.removeTitle(server),
            text = PairingText.REMOVE_SERVER,
            action = "Remove",
            onConfirm = { actions.removeServer(server) },
            onDismiss = { toRemove = null },
        )
    }
}

@Composable
private fun ConfirmDialog(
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
