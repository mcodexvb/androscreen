package dev.androscreen.client

import java.net.Socket
import java.security.MessageDigest
import java.security.cert.X509Certificate
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLSocket
import javax.net.ssl.X509TrustManager

/**
 * TLS to the PC. PCs use self-signed certificates, so instead of a CA check
 * we pin each PC's certificate fingerprint at pairing time (StreamClient
 * refuses unknown PCs that don't go through pairing).
 */
object Tls {
    private val acceptForPinning = object : X509TrustManager {
        override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) {}
        // Checked by fingerprint after the handshake; see StreamClient.
        override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
            if (chain.isEmpty()) throw java.security.cert.CertificateException("no certificate")
        }
        override fun getAcceptedIssuers(): Array<X509Certificate> = arrayOf()
    }

    fun wrap(raw: Socket, host: String, port: Int): SSLSocket {
        val ctx = SSLContext.getInstance("TLS")
        ctx.init(null, arrayOf(acceptForPinning), null)
        val s = ctx.socketFactory.createSocket(raw, host, port, true) as SSLSocket
        s.useClientMode = true
        s.startHandshake()
        return s
    }

    fun peerFingerprint(s: SSLSocket): ByteArray {
        val cert = s.session.peerCertificates.firstOrNull() ?: throw java.io.IOException("PC sent no certificate")
        return MessageDigest.getInstance("SHA-256").digest(cert.encoded)
    }
}
