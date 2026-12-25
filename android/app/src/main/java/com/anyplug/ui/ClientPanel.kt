package com.anyplug.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.anyplug.client.ClientSupport
import com.anyplug.model.DiscoveredServer
import com.anyplug.ui.components.DeviceCard
import com.anyplug.ui.components.EmptyState
import com.anyplug.ui.components.SectionHeader

/** Says what this device can do before offering any way to connect. */
@Composable
internal fun ClientSupportNotice(support: ClientSupport) {
    SectionHeader(support.title)
    Spacer(modifier = Modifier.height(8.dp))
    EmptyState(message = support.message)
}

@Composable
internal fun ClientPanel(
    discoveredServers: List<DiscoveredServer>,
    onConnect: (host: String, busId: String) -> Unit,
    onListDevices: (address: String) -> Unit,
    onRefresh: () -> Unit,
) {
    var serverToPickFrom by remember { mutableStateOf<DiscoveredServer?>(null) }

    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        SectionHeader("Discovered Servers")
        TextButton(onClick = onRefresh) {
            Text("Refresh", style = MaterialTheme.typography.labelLarge)
        }
    }

    Spacer(modifier = Modifier.height(8.dp))

    if (discoveredServers.isEmpty()) {
        EmptyState(
            message = "No USB/IP servers found. Ensure mDNS is enabled on the network.",
        )
    }
    discoveredServers.forEach { server ->
        DiscoveredServerCard(server) {
            when {
                server.requiresPairing -> onListDevices(server.address)
                server.devices.size == 1 ->
                    onConnect(server.address, server.devices.single().busId)
                server.devices.isNotEmpty() -> serverToPickFrom = server
            }
        }
    }

    // ── Per-device picker sheet ──────────────────────────────
    serverToPickFrom?.let { server ->
        DevicePickerSheet(
            serverHost = server.host,
            devices = server.devices,
            onPicked = { device ->
                serverToPickFrom = null
                onConnect(server.address, device.busId)
            },
            onDismiss = { serverToPickFrom = null },
        )
    }

    Spacer(modifier = Modifier.height(20.dp))

    ManualConnection(onConnect, onListDevices)
}

@Composable
private fun DiscoveredServerCard(server: DiscoveredServer, onAction: () -> Unit) {
    val (subtitle, action) = when {
        server.requiresPairing -> "Only for paired devices" to "Show devices"
        // The server exists but shares nothing: say so instead of hiding it.
        server.devices.isEmpty() ->
            "Server is not sharing any USB devices." to "No shared devices"
        else ->
            server.devices.joinToString(", ") { "${it.name} (${it.busId})" } to "Connect"
    }
    DeviceCard(
        title = server.host,
        subtitle = subtitle,
        actionLabel = action,
        onAction = onAction,
        modifier = Modifier.padding(vertical = 4.dp),
    )
}

@Composable
private fun ManualConnection(
    onConnect: (host: String, busId: String) -> Unit,
    onListDevices: (address: String) -> Unit,
) {
    var host by remember { mutableStateOf("") }
    var busId by remember { mutableStateOf("") }

    SectionHeader("Manual Connection")

    Spacer(modifier = Modifier.height(8.dp))

    OutlinedTextField(
        value = host,
        onValueChange = { host = it },
        label = { Text("Server address (host:port)") },
        placeholder = { Text("e.g. 192.168.1.100:3240") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )

    Spacer(modifier = Modifier.height(8.dp))

    OutlinedTextField(
        value = busId,
        onValueChange = { busId = it },
        label = { Text("Bus ID (optional)") },
        placeholder = { Text("e.g. 1-1") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )

    Spacer(modifier = Modifier.height(12.dp))

    Button(
        onClick = { if (busId.isBlank()) onListDevices(host) else onConnect(host, busId.trim()) },
        enabled = host.isNotBlank(),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Text(
            text = if (busId.isBlank()) "Show devices" else "Connect",
            fontWeight = FontWeight.SemiBold,
        )
    }
}
