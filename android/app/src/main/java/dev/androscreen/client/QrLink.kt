package dev.androscreen.client

/**
 * The PC app's "scan to connect" QR code:
 * `androscreen://connect?a=<ip>,<ip>&p=<port>&n=<name>&f=<sha-256 hex>`.
 */
data class QrLink(val addresses: List<String>, val port: Int, val name: String, val fingerprint: String) {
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
            return QrLink(addresses, port, q["n"].orEmpty().ifEmpty { addresses[0] }, fp)
        }

        private fun isIpv4(s: String) = s.split('.').let { p ->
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
