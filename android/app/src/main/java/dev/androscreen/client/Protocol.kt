package dev.androscreen.client

import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.nio.ByteBuffer

/**
 * Mirror of crates/protocol/src/lib.rs. Every message is
 * [type u8][length u32 BE][payload], all numbers big-endian.
 */
object Protocol {
    const val VERSION = 3
    const val DEFAULT_PORT = 27183
    const val MAX_PAYLOAD = 16 * 1024 * 1024

    const val HELLO: Int = 0x01
    const val STREAM_CONFIG: Int = 0x02
    const val VIDEO: Int = 0x10
    const val TOUCH: Int = 0x20
    const val PING: Int = 0x30
    const val PONG: Int = 0x31
    const val REQUEST_KEYFRAME: Int = 0x40
    const val PAIR_COMMIT: Int = 0x50
    const val PAIR_NONCE: Int = 0x51
    const val PAIR_REVEAL: Int = 0x52
    const val PAIR_CONFIRM: Int = 0x53
    const val PAIR_RESULT: Int = 0x54

    const val VIDEO_FLAG_CONFIG = 0b01
    const val VIDEO_FLAG_KEYFRAME = 0b10

    const val TOUCH_DOWN = 0
    const val TOUCH_MOVE = 1
    const val TOUCH_UP = 2
    const val TOUCH_CANCEL = 3
    const val TOUCH_HOVER_MOVE = 4
    const val TOUCH_HOVER_EXIT = 5

    const val TOOL_FINGER = 0
    const val TOOL_PEN = 1
    const val TOOL_ERASER = 2

    const val BUTTON_BARREL = 0b01

    class Frame(val type: Int, val payload: ByteArray)

    class VideoPacket(val flags: Int, val ptsUs: Long, val data: ByteArray, val offset: Int) {
        val size: Int get() = data.size - offset
        val isConfig: Boolean get() = (flags and VIDEO_FLAG_CONFIG) != 0
    }

    /** Reads one frame, or returns null at a clean end of stream. */
    fun read(input: DataInputStream): Frame? {
        val type = input.read()
        if (type < 0) return null
        val len = input.readInt()
        if (len < 0 || len > MAX_PAYLOAD) throw IOException("bad payload length $len")
        val payload = ByteArray(len)
        input.readFully(payload)
        return Frame(type, payload)
    }

    fun write(out: DataOutputStream, type: Int, payload: ByteArray) {
        out.writeByte(type)
        out.writeInt(payload.size)
        out.write(payload)
    }

    fun parseVideo(payload: ByteArray): VideoPacket {
        if (payload.size < 9) throw IOException("video packet too short")
        val buf = ByteBuffer.wrap(payload)
        val flags = buf.get().toInt() and 0xff
        val pts = buf.getLong()
        return VideoPacket(flags, pts, payload, 9)
    }

    fun touch(
        action: Int, pointerId: Int, tool: Int, buttons: Int, x: Float, y: Float, pressure: Float,
    ): ByteArray =
        ByteBuffer.allocate(16)
            .put(action.toByte())
            .put(pointerId.toByte())
            .put(tool.toByte())
            .put(buttons.toByte())
            .putFloat(x)
            .putFloat(y)
            .putFloat(pressure)
            .array()

    fun u64(value: Long): ByteArray = ByteBuffer.allocate(8).putLong(value).array()

    fun readU64(payload: ByteArray): Long = ByteBuffer.wrap(payload).getLong()

    /** JSON for the Hello message. Built by hand to avoid a JSON dependency. */
    class HelloInfo(val deviceName: String, val width: Int, val height: Int, val densityDpi: Int)

    fun hello(info: HelloInfo, token: String?, pair: Boolean): ByteArray {
        val o = org.json.JSONObject()
            .put("protocol_version", VERSION)
            .put("device_name", info.deviceName)
            .put("screen_width", info.width)
            .put("screen_height", info.height)
            .put("density_dpi", info.densityDpi)
            .put("pair", pair)
        if (token != null) o.put("token", token)
        return o.toString().toByteArray(Charsets.UTF_8)
    }
}
