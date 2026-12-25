package com.livesub.tv.protocol

import android.content.Context
import android.net.wifi.WifiManager
import com.google.gson.Gson
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.SocketTimeoutException
import java.util.concurrent.ConcurrentHashMap

/**
 * Automatic LAN UDP probe for SubNode v1 compute nodes (Windows PC, future Android phone nodes, etc.).
 * Listens on UDP 18768 and actively broadcasts discover probes so TV boxes connect with zero IP typing.
 */
class LanNodeDiscoverer(
    private val context: Context,
    private val discoveryPort: Int = SUBNODE_DISCOVERY_PORT
) {
    private val gson = Gson()
    private val nodeMap = ConcurrentHashMap<String, DiscoveredNode>()
    private val _nodes = MutableStateFlow<List<DiscoveredNode>>(emptyList())
    val nodes: StateFlow<List<DiscoveredNode>> = _nodes.asStateFlow()

    private var job: Job? = null
    private var multicastLock: WifiManager.MulticastLock? = null

    fun start(scope: CoroutineScope) {
        if (job?.isActive == true) return
        acquireMulticastLock()
        job = scope.launch(Dispatchers.IO) {
            var socket: DatagramSocket? = null
            try {
                socket = DatagramSocket(null).apply {
                    reuseAddress = true
                    broadcast = true
                    soTimeout = 500
                    bind(InetSocketAddress(discoveryPort))
                }
            } catch (_: Exception) {
                // Fallback to ephemeral port if 18768 is already taken by another app.
                socket = runCatching {
                    DatagramSocket().apply {
                        broadcast = true
                        soTimeout = 500
                    }
                }.getOrNull()
            }

            if (socket == null) return@launch
            try {
                val buf = ByteArray(4096)
                var lastProbeMs = 0L
                while (isActive) {
                    val now = System.currentTimeMillis()
                    if (now - lastProbeMs >= 2500L) {
                        sendDiscoverProbes(socket)
                        lastProbeMs = now
                        pruneExpired(now)
                    }
                    try {
                        val packet = DatagramPacket(buf, buf.size)
                        socket.receive(packet)
                        val text = String(packet.data, packet.offset, packet.length, Charsets.UTF_8)
                        val beacon = runCatching {
                            gson.fromJson(text, NodeBeacon::class.java)
                        }.getOrNull()
                        if (beacon != null && beacon.type == "beacon" && beacon.protocol.startsWith("subnode/")) {
                            val senderIp = packet.address.hostAddress ?: continue
                            val preferredIp = beacon.lanIps.firstOrNull { it == senderIp } ?: senderIp
                            nodeMap[beacon.nodeId] = DiscoveredNode(
                                host = preferredIp,
                                beacon = beacon,
                                lastSeenMs = System.currentTimeMillis()
                            )
                            publish()
                        }
                    } catch (_: SocketTimeoutException) {
                        // normal polling tick
                    } catch (_: Exception) {
                        delay(150)
                    }
                }
            } finally {
                runCatching { socket.close() }
                releaseMulticastLock()
            }
        }
    }

    fun stop() {
        job?.cancel()
        job = null
        releaseMulticastLock()
    }

    fun triggerRescan(scope: CoroutineScope) {
        scope.launch(Dispatchers.IO) {
            runCatching {
                DatagramSocket().use { sock ->
                    sock.broadcast = true
                    sendDiscoverProbes(sock)
                }
            }
        }
    }

    fun registerManualNode(node: DiscoveredNode) {
        nodeMap[node.beacon.nodeId.ifBlank { "manual-${node.host}" }] = node
        publish()
    }

    private fun sendDiscoverProbes(socket: DatagramSocket) {
        val payload = gson.toJson(DiscoverMessage()).toByteArray(Charsets.UTF_8)
        val targets = mutableSetOf<InetAddress>()
        runCatching { targets.add(InetAddress.getByName("255.255.255.255")) }
        runCatching {
            val ifaces = NetworkInterface.getNetworkInterfaces()
            while (ifaces != null && ifaces.hasMoreElements()) {
                val iface = ifaces.nextElement()
                if (!iface.isUp || iface.isLoopback) continue
                for (addr in iface.interfaceAddresses) {
                    val bcast = addr.broadcast
                    if (bcast is Inet4Address) {
                        targets.add(bcast)
                    }
                }
            }
        }
        for (target in targets) {
            runCatching {
                socket.send(DatagramPacket(payload, payload.size, target, discoveryPort))
            }
        }
    }

    private fun pruneExpired(nowMs: Long) {
        var changed = false
        val iter = nodeMap.entries.iterator()
        while (iter.hasNext()) {
            val entry = iter.next()
            if (nowMs - entry.value.lastSeenMs > 12_000L && !entry.key.startsWith("manual-")) {
                iter.remove()
                changed = true
            }
        }
        if (changed) publish()
    }

    private fun publish() {
        _nodes.value = nodeMap.values.sortedByDescending { it.lastSeenMs }
    }

    private fun acquireMulticastLock() {
        runCatching {
            val wm = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            if (multicastLock == null) {
                multicastLock = wm?.createMulticastLock("livesub-tv-probe")?.apply {
                    setReferenceCounted(false)
                }
            }
            multicastLock?.acquire()
        }
    }

    private fun releaseMulticastLock() {
        runCatching {
            if (multicastLock?.isHeld == true) multicastLock?.release()
        }
    }
}
