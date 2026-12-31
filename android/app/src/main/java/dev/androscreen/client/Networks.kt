package dev.androscreen.client

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import java.net.InetAddress

/**
 * Picks the local network (Wi-Fi, a phone's hotspot, Ethernet) to talk to the
 * PC on. Android sends traffic over mobile data when the Wi-Fi has no
 * internet, which is normal for hotspots and direct links, so sockets are
 * bound to the network that actually reaches the PC.
 */
object Networks {
    private fun cm(context: Context) =
        context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager

    /** Wi-Fi and Ethernet networks. */
    @Suppress("DEPRECATION")
    fun local(context: Context): List<Network> {
        val cm = cm(context)
        return cm.allNetworks.filter { n ->
            val caps = cm.getNetworkCapabilities(n) ?: return@filter false
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
        }
    }

    /** Whether [host] is a LAN, link-local, loopback or carrier-grade (100.64/10) address. */
    fun isLocalAddress(host: String): Boolean = try {
        val a = InetAddress.getByName(host)
        val b = a.address
        a.isSiteLocalAddress || a.isLinkLocalAddress || a.isLoopbackAddress ||
            (b.size == 4 && (b[0].toInt() and 0xff) == 100 && (b[1].toInt() and 0xc0) == 64) ||
            (b.size == 16 && (b[0].toInt() and 0xfe) == 0xfc)
    } catch (e: Exception) {
        false
    }

    /** Like [isLocalAddress], for the main thread: false for host names, which would need a lookup. */
    fun isLocalAddressLiteral(host: String): Boolean =
        host.isNotEmpty() && host.all { it.isDigit() || it == '.' || it == ':' || it in 'a'..'f' || it in 'A'..'F' } &&
            (host.contains(':') || host.count { it == '.' } == 3) && isLocalAddress(host)

    /** The local network whose subnet contains [host], or null to use the default route. */
    fun bindTo(context: Context, host: String): Network? = try {
        val addr = InetAddress.getByName(host)
        if (addr.isLoopbackAddress) null else {
            val cm = cm(context)
            local(context).firstOrNull { n ->
                cm.getLinkProperties(n)?.routes?.any { !it.isDefaultRoute && it.matches(addr) } == true
            }
        }
    } catch (e: Exception) {
        null
    }
}
