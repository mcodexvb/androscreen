package dev.androscreen.client

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream

class ProtocolTest {
    @Test
    fun touchLayoutMatchesRust() {
        // Same bytes as touch_wire_layout_is_stable in crates/protocol/src/lib.rs.
        val expected = byteArrayOf(0, 1, 1, 1, 0x3f, 0, 0, 0, 0x3f, 0x80.toByte(), 0, 0, 0x3f, 0x80.toByte(), 0, 0)
        val actual = Protocol.touch(
            Protocol.TOUCH_DOWN, 1, Protocol.TOOL_PEN, Protocol.BUTTON_BARREL, 0.5f, 1.0f, 1.0f,
        )
        assertArrayEquals(expected, actual)
    }

    @Test
    fun mouseLayoutMatchesRust() {
        // Same bytes as mouse_layout_is_pinned in crates/protocol/src/lib.rs.
        val expected = byteArrayOf(
            2, 2, 0, 0, 0x3f, 0, 0, 0, 0x3f, 0x80.toByte(), 0, 0, 0xbf.toByte(), 0x80.toByte(), 0, 0,
        )
        val actual = Protocol.mouse(Protocol.MOUSE_BUTTON_DOWN, Protocol.MOUSE_RIGHT, 0.5f, 1.0f, -1.0f)
        assertArrayEquals(expected, actual)
    }

    @Test
    fun framingRoundTrips() {
        val bytes = ByteArrayOutputStream()
        Protocol.write(DataOutputStream(bytes), Protocol.PING, Protocol.u64(42))
        val frame = Protocol.read(DataInputStream(ByteArrayInputStream(bytes.toByteArray())))!!
        assertEquals(Protocol.PING, frame.type)
        assertEquals(42L, Protocol.readU64(frame.payload))
    }

    @Test
    fun parsesVideoHeader() {
        val payload = byteArrayOf(Protocol.VIDEO_FLAG_CONFIG.toByte(), 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 1, 0x67)
        val pkt = Protocol.parseVideo(payload)
        assertEquals(7L, pkt.ptsUs)
        assertEquals(true, pkt.isConfig)
        assertEquals(5, pkt.size)
    }
}
