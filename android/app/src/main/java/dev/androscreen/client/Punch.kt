package dev.androscreen.client

/**
 * Reaching a paired PC when neither network lets connections in: the native
 * library (crates/punch) finds the PC through the public BitTorrent DHT,
 * punches a UDP path through both routers, and offers it as a port on
 * 127.0.0.1. The usual TLS session then runs over that port, with the
 * PC's pinned certificate and the device key, exactly as at home.
 */
object Punch {
    private val loaded: Boolean by lazy {
        try {
            System.loadLibrary("androscreen_punch")
            true
        } catch (e: Throwable) {
            false
        }
    }

    @JvmStatic private external fun connect(token: String, timeoutMs: Int): Int
    @JvmStatic private external fun relay(url: String, token: String): Int
    @JvmStatic private external fun lastError(): String

    /** Blocks (up to [timeoutMs]); returns the local port, or throws with the reason. */
    fun open(token: String, timeoutMs: Int = 45_000): Int {
        if (!loaded) throw SetupException("Connecting through the internet isn't available in this build.")
        val port = connect(token, timeoutMs)
        if (port <= 0) throw SetupException("Couldn't reach the PC through the internet: ${lastError()}")
        return port
    }

    /** Joins the PC through its cloud relay; returns the local port, or throws with the reason. */
    fun openRelay(url: String, token: String): Int {
        if (!loaded) throw SetupException("Connecting through the internet isn't available in this build.")
        val port = relay(url, token)
        if (port <= 0) throw SetupException("Couldn't reach the PC through the relay: ${lastError()}")
        return port
    }
}
