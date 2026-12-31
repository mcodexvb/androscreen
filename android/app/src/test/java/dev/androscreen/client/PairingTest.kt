package dev.androscreen.client

import org.junit.Assert.assertEquals
import org.junit.Test

class PairingTest {
    @Test
    fun codeMatchesRust() {
        // Same vector as code_is_pinned in crates/protocol/src/pairing.rs.
        val code = Pairing.code(ByteArray(32) { 0x11 }, ByteArray(32) { 0x22 }, ByteArray(32) { 0x33 })
        assertEquals("322 306", Pairing.format(code))
    }

    @Test
    fun passwordProofMatchesRust() {
        // Same vector as password_proof_is_pinned in crates/protocol/src/pairing.rs.
        val proof = Pairing.passwordProof("hunter2", ByteArray(32) { 0x11 }, ByteArray(32) { 0x22 }, ByteArray(32) { 0x33 })
        assertEquals("4a656c3b47c687830d61d05d396eac9559d00b30c1f68f22029a2de49764bf87", Pairing.hex(proof))
    }

    @Test
    fun hmacMatchesRfc4231() {
        val mac = Pairing.hmac("Jefe".toByteArray(), "what do ya want for nothing?".toByteArray())
        assertEquals("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843", Pairing.hex(mac))
    }

    @Test
    fun formatPads() {
        assertEquals("000 042", Pairing.format(42))
    }
}
