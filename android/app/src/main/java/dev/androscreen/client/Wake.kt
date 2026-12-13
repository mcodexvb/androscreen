package dev.androscreen.client

import android.content.Context
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress

/**
 * Wake-on-LAN: wakes a sleeping PC on this network with a "magic packet"
 * (6 x 0xFF, then its network card's address 16 times), sent as a broadcast
 * on the Wi-Fi. The PC must have Wake-on-LAN on, and usually a cable.
 */
object Wake {
    fun parseMac(s: String): ByteArray? {
        val parts = s.split(':', '-')
        if (parts.size != 6) return null
        return ByteArray(6) { parts[it].toIntOrNull(16)?.toByte() ?: return null }
    }

    fun packet(mac: ByteArray): ByteArray =
        ByteArray(6) { 0xFF.toByte() } + ByteArray(16 * 6) { mac[it % 6] }

    /** Sends the packets; returns how many were sent. Call off the main thread. */
    fun send(context: Context, macs: List<String>): Int {
        var sent = 0
        val packets = macs.mapNotNull { parseMac(it) }.map { packet(it) }
        if (packets.isEmpty()) return 0
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as android.net.ConnectivityManager
        val networks = Networks.local(context).ifEmpty { listOf(null) }
        for (n in networks) {
            // The general broadcast and this network's own (e.g. 192.168.1.255).
            val targets = mutableListOf<InetAddress>(InetAddress.getByName("255.255.255.255"))
            n?.let { cm.getLinkProperties(it) }?.linkAddresses?.forEach { la ->
                val a = la.address
                if (a is Inet4Address) {
                    val ip = a.address.fold(0) { acc, b -> (acc shl 8) or (b.toInt() and 0xff) }
                    val mask = if (la.prefixLength == 0) 0 else -1 shl (32 - la.prefixLength)
                    val b = ip or mask.inv()
                    targets += InetAddress.getByAddress(byteArrayOf(
                        (b ushr 24).toByte(), (b ushr 16).toByte(), (b ushr 8).toByte(), b.toByte()))
                }
            }
            try {
                DatagramSocket().use { s ->
                    s.broadcast = true
                    n?.bindSocket(s)
                    for (p in packets) for (t in targets) for (port in intArrayOf(9, 7)) {
                        try {
                            s.send(DatagramPacket(p, p.size, t, port))
                            sent++
                        } catch (ignored: Exception) {}
                    }
                }
            } catch (ignored: Exception) {}
        }
        return sent
    }
}
