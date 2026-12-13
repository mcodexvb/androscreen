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
