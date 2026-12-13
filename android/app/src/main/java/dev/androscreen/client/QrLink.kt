package dev.androscreen.client

/**
 * The PC app's "scan to connect" QR code:
 * `androscreen://connect?a=<ip>,<ip>&p=<port>&n=<name>&f=<sha-256 hex>[&i=<ip:port>,…]`.
 * [internet] holds the addresses a paired tablet can use from outside the
 * local network (an IPv4 with the router's port, or `[ipv6]:port`).
 */
data class QrLink(
    val addresses: List<String>,
    val port: Int,
    val name: String,
    val fingerprint: String,
    val internet: List<Endpoint> = emptyList(),
) {
    data class Endpoint(val host: String, val port: Int) {
        override fun toString() = if (host.contains(':')) "[$host]:$port" else "$host:$port"

        companion object {
            /** `1.2.3.4:5` or `[2001:db8::1]:5`; only IP literals. */
            fun parse(s: String): Endpoint? {
                val t = s.trim()
                val (h, p) = if (t.startsWith("[")) {
                    val end = t.indexOf("]:")
                    if (end < 0) return null
                    t.substring(1, end) to t.substring(end + 2)
                } else {
                    val i = t.lastIndexOf(':')
                    if (i <= 0) return null
                    t.substring(0, i) to t.substring(i + 1)
                }
                val port = p.toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
                val ok = if (h.contains(':')) h.matches(Regex("[0-9a-fA-F:.]{2,45}")) else isIpv4(h)
                return if (ok) Endpoint(h, port) else null
            }
        }
    }

    companion object {
        fun parse(text: String): QrLink? {
            val prefix = "androscreen://connect?"
            if (!text.startsWith(prefix)) return null
            val q = text.removePrefix(prefix).split('&').mapNotNull {
                val i = it.indexOf('=')
                if (i <= 0) null else it.substring(0, i) to decode(it.substring(i + 1))
            }.toMap()
            val addresses = q["a"]?.split(',')?.map { it.trim() }?.filter { isIpv4(it) }.orEmpty()
            val port = q["p"]?.toIntOrNull()?.takeIf { it in 1..65535 } ?: Protocol.DEFAULT_PORT
            val fp = q["f"]?.lowercase().orEmpty()
            if (addresses.isEmpty() || !fp.matches(Regex("[0-9a-f]{64}"))) return null
            val internet = q["i"]?.split(',')?.mapNotNull { Endpoint.parse(it) }.orEmpty().take(6)
            return QrLink(addresses, port, q["n"].orEmpty().ifEmpty { addresses[0] }, fp, internet)
        }

        internal fun isIpv4(s: String) = s.split('.').let { p ->
            p.size == 4 && p.all { it.toIntOrNull()?.let { n -> n in 0..255 } == true }
        }

        private fun decode(s: String): String {
            val out = java.io.ByteArrayOutputStream()
            var i = 0
            while (i < s.length) {
                val c = s[i]
                if (c == '%' && i + 2 < s.length) {
                    val b = s.substring(i + 1, i + 3).toIntOrNull(16)
                    if (b != null) { out.write(b); i += 3; continue }
                }
                out.write(c.toString().toByteArray(Charsets.UTF_8))
                i += 1
            }
            return out.toString("UTF-8")
        }
    }
}
