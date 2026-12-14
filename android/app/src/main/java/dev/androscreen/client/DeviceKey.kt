package dev.androscreen.client

import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Log
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.spec.ECGenParameterSpec

/**
 * This tablet's device key: an ECDSA P-256 key made inside Android's
 * Keystore (the secure chip where the tablet has one). The private half can't
 * be read or copied out, even by this app. The PC stores the public half when
 * pairing and asks for a signature on every connection, so the access token
 * alone (from a backup, a rooted phone or another app) is not enough to
 * connect. Mirrors `prove_device` in crates/host/src/server.rs.
 */
object DeviceKey {
    private const val TAG = "AndroScreen"
    private const val ALIAS = "androscreen-device-key-v1"
    private val LABEL = "androscreen-device-auth-v1".toByteArray(Charsets.US_ASCII)

    /** What gets signed: label, the PC's certificate fingerprint, the PC's challenge. */
    /** What we sign to unlock the PC's lock screen (see the host's pairing::unlock_message). */
    fun unlockMessage(challenge: ByteArray): ByteArray =
        "androscreen-unlock-v1\u0000".toByteArray(Charsets.US_ASCII) + challenge

    fun authMessage(certFingerprint: ByteArray, challenge: ByteArray): ByteArray =
        LABEL + certFingerprint + challenge

    /** Hex X.509 public key, creating the key on first use. Null if the Keystore fails. */
    fun publicKeyHex(): String? = try {
        val ks = keyStore()
        if (!ks.containsAlias(ALIAS)) create()
        Pairing.hex(ks.getCertificate(ALIAS).publicKey.encoded)
    } catch (e: Exception) {
        Log.w(TAG, "device key unavailable", e)
        null
    }

    /** DER ECDSA signature, or null if there is no key (it was never made, or was wiped). */
    fun sign(message: ByteArray): ByteArray? = try {
        val key = keyStore().getKey(ALIAS, null) as? PrivateKey
        key?.let {
            Signature.getInstance("SHA256withECDSA").run {
                initSign(it)
                update(message)
                sign()
            }
        }
    } catch (e: Exception) {
        Log.w(TAG, "device key signature failed", e)
        null
    }

    private fun keyStore() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    private fun create() {
        fun generate(strongBox: Boolean) {
            val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_SIGN)
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .apply { if (strongBox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) setIsStrongBoxBacked(true) }
                .build()
            KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore").run {
                initialize(spec)
                generateKeyPair()
            }
        }
        // The dedicated security chip if there is one, else the normal secure hardware.
        try {
            generate(strongBox = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P)
        } catch (e: Exception) {
            generate(strongBox = false)
        }
    }
}
