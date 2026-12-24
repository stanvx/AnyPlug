package com.anyplug.tv.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.anyplug.model.DiscoveredServer
import com.anyplug.model.RemoteDevice

/** Servers to connect to, for devices where that can work at all. */
@Composable
internal fun TvClientSection(
    discoveredServers: List<DiscoveredServer>,
    onConnectToServer: (host: String, busId: String) -> Unit,
    onListDevices: (address: String) -> Unit,
) {
    TvSectionHeader("Client — Connect to Remote Server")

    Spacer(modifier = Modifier.height(16.dp))

    if (discoveredServers.isEmpty()) {
        TvEmptyState(
            message = "No USB/IP servers found. Ensure mDNS is enabled " +
                "on the network.",
        )
    } else {
        TvFocusGroup {
            discoveredServers.forEach { server ->
                if (server.requiresPairing) {
                    TvDeviceCard(
                        title = server.host,
                        subtitle = "Only for paired devices",
                        actionLabel = "Show devices",
                        onAction = { onListDevices(server.address) },
                    )
                } else {
                    TvServerCard(server) { onConnectToServer(server.address, it.busId) }
                }
            }
        }
    }

    Spacer(modifier = Modifier.height(40.dp))

    // ── Manual connection ──────────────────────────────────
    TvSectionHeader("Manual Connection")

    Spacer(modifier = Modifier.height(16.dp))

    TvConnectionInput(onConnect = onConnectToServer, onListDevices = onListDevices)
}

@Composable
private fun TvServerCard(server: DiscoveredServer, onConnect: (RemoteDevice) -> Unit) {
    TvCard {
        Column(modifier = Modifier.padding(20.dp)) {
            Text(
                text = server.host,
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.padding(bottom = 8.dp),
            )

            server.devices.forEach { device ->
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 8.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "${device.name} (${device.busId})",
                        style = MaterialTheme.typography.bodyLarge,
                        modifier = Modifier
                            .weight(1f)
                            .padding(end = 16.dp),
                    )
                    TvButton(label = "Connect", onClick = { onConnect(device) })
                }
            }
        }
    }
}

/** Devices of a server that does not advertise them. */
@Composable
internal fun TvDevicePicker(
    server: DiscoveredServer,
    onPicked: (RemoteDevice) -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Devices on ${server.host}") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                server.devices.forEach { device ->
                    TvButton(
                        label = "${device.name} (${device.busId})",
                        onClick = { onPicked(device) },
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
