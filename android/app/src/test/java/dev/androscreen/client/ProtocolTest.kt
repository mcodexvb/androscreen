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

    private fun mouse(kind: Int, x: Float, y: Float, amount: Float = 0f) =
        Protocol.Frame(Protocol.MOUSE, Protocol.mouse(kind, 0, x, y, amount))

    private fun finger(action: Int, id: Int, x: Float) =
        Protocol.Frame(Protocol.TOUCH, Protocol.touch(action, id, Protocol.TOOL_FINGER, 0, x, 0f, 1f))

    @Test
    fun coalescesMovesButKeepsPresses() {
        val batch = listOf(
            mouse(Protocol.MOUSE_MOVE_RELATIVE, 1f, 2f),
            mouse(Protocol.MOUSE_MOVE_RELATIVE, 3f, 4f),
            Protocol.Frame(Protocol.MOUSE, Protocol.mouse(Protocol.MOUSE_BUTTON_DOWN, Protocol.MOUSE_LEFT, 0f, 0f, 0f)),
            mouse(Protocol.MOUSE_MOVE_ABSOLUTE, 0.1f, 0.1f),
            mouse(Protocol.MOUSE_MOVE_ABSOLUTE, 0.2f, 0.2f),
            mouse(Protocol.MOUSE_WHEEL, 0f, 0f, 0.5f),
            mouse(Protocol.MOUSE_WHEEL, 0f, 0f, 0.25f),
        )
        val out = Protocol.coalesce(batch)
        assertEquals(4, out.size)
        val rel = java.nio.ByteBuffer.wrap(out[0].payload)
        assertEquals(4f, rel.getFloat(4), 0f)
        assertEquals(6f, rel.getFloat(8), 0f)
        assertEquals(Protocol.MOUSE_BUTTON_DOWN, out[1].payload[0].toInt())
        assertEquals(0.2f, java.nio.ByteBuffer.wrap(out[2].payload).getFloat(4), 0f)
        assertEquals(0.75f, java.nio.ByteBuffer.wrap(out[3].payload).getFloat(12), 0f)
    }

    @Test
    fun coalescesFingerMovesPerFinger() {
        val batch = listOf(
            finger(Protocol.TOUCH_DOWN, 0, 0.0f),
            finger(Protocol.TOUCH_MOVE, 0, 0.1f),
            finger(Protocol.TOUCH_MOVE, 1, 0.5f),
            finger(Protocol.TOUCH_MOVE, 0, 0.2f),
            finger(Protocol.TOUCH_MOVE, 1, 0.6f),
            finger(Protocol.TOUCH_UP, 0, 0.2f),
        )
        val out = Protocol.coalesce(batch)
        assertEquals(4, out.size)
        assertEquals(0.2f, java.nio.ByteBuffer.wrap(out[1].payload).getFloat(4), 0f)
        assertEquals(0.6f, java.nio.ByteBuffer.wrap(out[2].payload).getFloat(4), 0f)
        assertEquals(Protocol.TOUCH_UP, out[3].payload[0].toInt())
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

    @Test
    fun inkLayoutMatchesTheHost() {
        // Same bytes as the host's ink_layout_is_pinned test.
        val b = Protocol.ink(Protocol.INK_POINT, 0x04010203, 0.5f, 1f, -1f)
        val want = intArrayOf(1, 1, 2, 3, 4, 0, 0, 0, 0x3f, 0, 0, 0, 0x3f, 0x80, 0, 0, 0xbf, 0x80, 0, 0)
        org.junit.Assert.assertArrayEquals(want.map { it.toByte() }.toByteArray(), b)
    }
}
