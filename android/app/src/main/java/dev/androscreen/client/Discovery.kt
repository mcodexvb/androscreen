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

    /** Blocks for about [timeoutMs]; call from a background thread. */
    fun scan(timeoutMs: Int = 1500): List<Found> {
        val found = LinkedHashMap<String, Found>()
        DatagramSocket().use { socket ->
            socket.broadcast = true
            socket.soTimeout = 300
            for (target in broadcastAddresses()) {
                try {
                    socket.send(DatagramPacket(MAGIC, MAGIC.size, target, PORT))
                } catch (ignored: Exception) {
                }
            }
            val deadline = System.currentTimeMillis() + timeoutMs
            val buf = ByteArray(1024)
            while (System.currentTimeMillis() < deadline) {
                val packet = DatagramPacket(buf, buf.size)
                try {
                    socket.receive(packet)
                } catch (ignored: SocketTimeoutException) {
                    continue
                }
                try {
                    val o = JSONObject(String(packet.data, 0, packet.length, Charsets.UTF_8))
                    val address = packet.address.hostAddress ?: continue
                    val f = Found(o.getString("name"), address, o.getInt("port"), o.getString("fingerprint"))
                    found[f.fingerprint + "@" + address] = f
                } catch (ignored: Exception) {
                    // Not one of ours.
                }
            }
        }
        return found.values.toList()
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
