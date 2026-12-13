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
    fun formatPads() {
        assertEquals("000 042", Pairing.format(42))
    }
}
