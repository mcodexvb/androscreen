package dev.androscreen.client

import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.SocketTimeoutException

/** Finds AndroScreen PCs on the local network with a UDP broadcast. */
object Discovery {
    const val PORT = 27184
    private val MAGIC = "ANDROSCREEN_DISCOVER_V1".toByteArray(Charsets.US_ASCII)

    data class Found(val name: String, val address: String, val port: Int, val fingerprint: String)

    /**
     * Blocks for about [timeoutMs]; call from a background thread. Asks on
     * the default route (which also covers this tablet's own hotspot) and on
     * every Wi-Fi network, since one without internet isn't the default.
     */
    fun scan(context: android.content.Context, timeoutMs: Int = 1500): List<Found> {
        val found = LinkedHashMap<String, Found>()
        val sockets = mutableListOf(DatagramSocket())
        for (n in Networks.local(context)) {
            try {
                val s = DatagramSocket()
                n.bindSocket(s)
                sockets += s
            } catch (ignored: Exception) {
            }
        }
        try {
            for (socket in sockets) {
                socket.broadcast = true
                socket.soTimeout = 50
                for (target in broadcastAddresses()) {
                    try {
                        socket.send(DatagramPacket(MAGIC, MAGIC.size, target, PORT))
                    } catch (ignored: Exception) {
                    }
                }
            }
            val deadline = System.currentTimeMillis() + timeoutMs
            val buf = ByteArray(1024)
            while (System.currentTimeMillis() < deadline) {
                for (socket in sockets) {
                    val packet = DatagramPacket(buf, buf.size)
                    try {
                        socket.receive(packet)
                    } catch (ignored: SocketTimeoutException) {
                        continue
                    } catch (ignored: Exception) {
                        continue
                    }
                    parse(packet)?.let { found[it.fingerprint + "@" + it.address] = it }
                }
            }
        } finally {
            sockets.forEach { it.close() }
        }
        return found.values.toList()
    }

    private fun parse(packet: DatagramPacket): Found? {
        try {
            val o = JSONObject(String(packet.data, 0, packet.length, Charsets.UTF_8))
            val address = packet.address.hostAddress ?: return null
            return Found(o.getString("name"), address, o.getInt("port"), o.getString("fingerprint"))
        } catch (ignored: Exception) {
            // Not one of ours.
            return null
        }
    }

    private fun broadcastAddresses(): List<InetAddress> {
        val out = mutableListOf<InetAddress>(InetAddress.getByName("255.255.255.255"))
        try {
            for (nif in NetworkInterface.getNetworkInterfaces()) {
                if (!nif.isUp || nif.isLoopback) continue
                for (a in nif.interfaceAddresses) a.broadcast?.let { out.add(it) }
            }
        } catch (ignored: Exception) {
        }
        return out.distinct()
    }
}
