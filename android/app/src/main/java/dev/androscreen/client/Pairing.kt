package dev.androscreen.client

import android.content.Context
import org.json.JSONObject
import java.security.MessageDigest
import java.security.SecureRandom

/** Mirror of crates/protocol/src/pairing.rs. */
object Pairing {
    private val LABEL = "androscreen-pairing-v1".toByteArray(Charsets.US_ASCII)

    fun sha256(vararg parts: ByteArray): ByteArray {
        val md = MessageDigest.getInstance("SHA-256")
        parts.forEach { md.update(it) }
        return md.digest()
    }

    fun nonce(): ByteArray = ByteArray(32).also { SecureRandom().nextBytes(it) }

    fun code(certFingerprint: ByteArray, hostNonce: ByteArray, phoneNonce: ByteArray): Int {
        val d = sha256(LABEL, certFingerprint, hostNonce, phoneNonce)
        val v = ((d[0].toLong() and 0xff) shl 24) or ((d[1].toLong() and 0xff) shl 16) or
            ((d[2].toLong() and 0xff) shl 8) or (d[3].toLong() and 0xff)
        return (v % 1_000_000L).toInt()
    }

    fun format(code: Int): String {
        val s = code.toString().padStart(6, '0')
        return s.substring(0, 3) + " " + s.substring(3)
    }

    fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }

    /**
     * The PC's optional pairing password, proved without sending it. Mirrors
     * `password_key` / `password_proof` in crates/protocol/src/pairing.rs.
     */
    fun passwordProof(password: String, certFingerprint: ByteArray, hostNonce: ByteArray, phoneNonce: ByteArray): ByteArray {
        val salt = "androscreen-password-v1".toByteArray(Charsets.US_ASCII) + certFingerprint
        val key = pbkdf2(password.toByteArray(Charsets.UTF_8), salt, PASSWORD_ROUNDS)
        val msg = "androscreen-password-proof-v1".toByteArray(Charsets.US_ASCII) + certFingerprint + hostNonce + phoneNonce
        return hmac(key, msg)
    }

    private const val PASSWORD_ROUNDS = 100_000

    fun hmac(key: ByteArray, msg: ByteArray): ByteArray {
        // An empty password is a valid HMAC key, but SecretKeySpec refuses empty keys;
        // HMAC pads keys with zeros, so one zero byte gives the same result.
        val k = if (key.isEmpty()) ByteArray(1) else key
        val mac = javax.crypto.Mac.getInstance("HmacSHA256")
        mac.init(javax.crypto.spec.SecretKeySpec(k, "HmacSHA256"))
        return mac.doFinal(msg)
    }

    /** PBKDF2-HMAC-SHA256, one 32-byte block. */
    fun pbkdf2(password: ByteArray, salt: ByteArray, rounds: Int): ByteArray {
        val k = if (password.isEmpty()) ByteArray(1) else password
        val mac = javax.crypto.Mac.getInstance("HmacSHA256")
        mac.init(javax.crypto.spec.SecretKeySpec(k, "HmacSHA256"))
        var u = mac.doFinal(salt + byteArrayOf(0, 0, 0, 1))
        val out = u.copyOf()
        for (i in 1 until rounds) {
            u = mac.doFinal(u)
            for (j in out.indices) out[j] = (out[j].toInt() xor u[j].toInt()).toByte()
        }
        return out
    }
}

/**
 * PCs this phone has paired with, keyed by certificate fingerprint (hex).
 * The access token is what the PC checks; the fingerprint is what we check.
 */
class PairedHosts(context: Context) {
    private val prefs = context.getSharedPreferences("paired_hosts", Context.MODE_PRIVATE)

    data class Host(val fingerprint: String, val name: String, val token: String, val address: String)

    fun get(fingerprint: String): Host? {
        val json = prefs.getString(fingerprint, null) ?: return null
        val o = JSONObject(json)
        return Host(fingerprint, o.optString("name"), o.optString("token"), o.optString("address"))
    }

    fun put(host: Host) {
        val o = JSONObject().put("name", host.name).put("token", host.token).put("address", host.address)
        prefs.edit().putString(host.fingerprint, o.toString()).apply()
    }

    fun all(): List<Host> = prefs.all.keys.mapNotNull { get(it) }

    /** The fingerprint we last saw at this address, to warn if a PC's identity changes. */
    fun fingerprintAt(address: String): String? = all().firstOrNull { it.address == address }?.fingerprint
}
