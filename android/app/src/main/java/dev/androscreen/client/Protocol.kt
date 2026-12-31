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
    const val VERSION = 4
    const val DEFAULT_PORT = 27183
    const val MAX_PAYLOAD = 16 * 1024 * 1024

    const val HELLO: Int = 0x01
    const val STREAM_CONFIG: Int = 0x02
    const val VIDEO: Int = 0x10
    const val TOUCH: Int = 0x20
    const val VIDEO_PAUSE: Int = 0x41
    const val SCREEN_SIZE: Int = 0x42
    const val MOUSE: Int = 0x21
    const val TEXT: Int = 0x22
    const val KEY: Int = 0x23
    const val KEY_COMBO: Int = 0x24
    const val PING: Int = 0x30
    const val PONG: Int = 0x31
    const val REQUEST_KEYFRAME: Int = 0x40
    const val PAIR_COMMIT: Int = 0x50
    const val PAIR_NONCE: Int = 0x51
    const val PAIR_REVEAL: Int = 0x52
    const val PAIR_CONFIRM: Int = 0x53
    const val PAIR_RESULT: Int = 0x54
    /** PC -> tablet, 32 bytes: sign this with the device key (see DeviceKey). */
    const val AUTH_CHALLENGE: Int = 0x55
    /** Tablet -> PC: the ECDSA signature. */
    const val AUTH_PROOF: Int = 0x56
    const val CLIPBOARD: Int = 0x70
    const val SCREENSHOT: Int = 0x71
    const val NOTICE: Int = 0x72
    const val FILE_OFFER: Int = 0x73
    const val FILE_DATA: Int = 0x74
    const val FILE_END: Int = 0x75
    const val FILE_CHUNK = 128 * 1024
    /** PC -> tablet, JSON {host_name}: this connection now carries only files (see [FileLink]). */
    const val FILES_READY: Int = 0x76
    /** Both ways, on a file link: id i32, status u8 ([FILE_SAVED]…), then a UTF-8 reason. */
    const val FILE_ACK: Int = 0x7B
    /** PC -> tablet, empty: files are waiting on the PC, please open a file link. */
    const val OPEN_FILE_LINK: Int = 0x7C
    const val FILE_LINK_CHUNK = 256 * 1024
    const val FILE_SAVED = 0
    const val FILE_FAILED = 1
    const val FILE_CANCELLED = 2
    /** HELLO "purpose" of a file link. */
    const val PURPOSE_FILES = "files"
    const val DISPLAYS: Int = 0x77
    const val SELECT_DISPLAY: Int = 0x78
    const val INK: Int = 0x79
    const val APP_CONTEXT: Int = 0x7A
    /** Tablet -> PC, JSON: the camera stream started ({on, width, height, rotation, front}) or stopped. */
    const val CAMERA_STATE: Int = 0x80
    /** Tablet -> PC: H.264 from the tablet's camera, laid out like VIDEO. */
    const val CAMERA_VIDEO: Int = 0x82
    /** Tablet -> PC, JSON: the microphone stream started ({on, rate, channels}) or stopped. */
    const val MIC_STATE: Int = 0x83
    /** Tablet -> PC: pts u64 (µs), then 16-bit little-endian PCM. */
    const val MIC_AUDIO: Int = 0x85
    /** Tablet -> PC, JSON {on}: play the PC's sound here, or stop. */
    const val PC_AUDIO_STATE: Int = 0x86
    /** PC -> tablet, JSON {codec, sample_rate, channels, asc}: the PC's sound starts. */
    const val PC_AUDIO_CONFIG: Int = 0x87
    /** PC -> tablet: pts u64 (µs), then one raw AAC frame. */
    const val PC_AUDIO: Int = 0x88
    /** Tablet -> PC, 1 byte: 1 = blank the PC's own monitors (privacy mode), 0 = show them. */
    const val PRIVACY: Int = 0x89
    /** PC -> tablet, JSON {macs}: the PC's network card addresses, for Wake-on-LAN. */
    const val WAKE_INFO: Int = 0x8A
    /** Host -> client, 1 byte: bit 0 = PC locked, bit 1 = it can be unlocked from here. */
    const val PC_LOCKED: Int = 0x90
    /** Client -> host, empty: the user tapped Unlock. */
    const val UNLOCK_REQUEST: Int = 0x91
    /** Host -> client, 32 bytes from the PC's unlock service, to sign. */
    const val UNLOCK_CHALLENGE: Int = 0x92
    /** Client -> host: signature over [DeviceKey.unlockMessage]. */
    const val UNLOCK_PROOF: Int = 0x93

    /** Host -> phone, UTF-8 reason, just before the host ends the session. */
    const val ERROR: Int = 0x60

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

    const val MOUSE_MOVE_ABSOLUTE = 0
    const val MOUSE_MOVE_RELATIVE = 1
    const val MOUSE_BUTTON_DOWN = 2
    const val MOUSE_BUTTON_UP = 3
    const val MOUSE_WHEEL = 4
    const val MOUSE_HWHEEL = 5

    const val MOUSE_LEFT = 1
    const val MOUSE_RIGHT = 2
    const val MOUSE_MIDDLE = 3

    const val KEY_BACKSPACE = 1
    const val KEY_ENTER = 2
    const val KEY_TAB = 3
    const val KEY_ESCAPE = 4
    const val KEY_LEFT = 5
    const val KEY_RIGHT = 6
    const val KEY_UP = 7
    const val KEY_DOWN = 8
    const val KEY_DELETE = 9
    const val KEY_HOME = 10
    const val KEY_END = 11
    const val KEY_PAGE_UP = 12
    const val KEY_PAGE_DOWN = 13
    /** F1..F12 are 14..25. */
    const val KEY_F1 = 14
    const val KEY_SPACE = 26
    /** Media keys: the PC's volume and its music/video player. */
    const val KEY_VOLUME_UP = 27
    const val KEY_VOLUME_DOWN = 28
    const val KEY_VOLUME_MUTE = 29
    const val KEY_PLAY_PAUSE = 30
    const val KEY_NEXT_TRACK = 31
    const val KEY_PREV_TRACK = 32

    const val MOD_CTRL = 1
    const val MOD_ALT = 2
    const val MOD_SHIFT = 4
    const val MOD_WIN = 8

    const val COMBO_TAP = 0
    const val COMBO_DOWN = 1
    const val COMBO_UP = 2

    /** [key] is 0 (modifiers only), a KEY_* value, or an uppercase letter/digit as a char code. */
    fun combo(action: Int, mods: Int, key: Int): ByteArray =
        byteArrayOf(action.toByte(), mods.toByte(), key.toByte())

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

    /** kind u8, button u8 (0 = none), 2 reserved bytes, x f32, y f32, amount f32. */
    fun mouse(kind: Int, button: Int, x: Float, y: Float, amount: Float): ByteArray =
        ByteBuffer.allocate(16)
            .put(kind.toByte())
            .put(button.toByte())
            .put(0)
            .put(0)
            .putFloat(x)
            .putFloat(y)
            .putFloat(amount)
            .array()

    const val INK_BEGIN = 0
    const val INK_POINT = 1
    const val INK_END = 2
    const val INK_UNDO = 3
    const val INK_CLEAR = 4

    /** [color] is ARGB; [width] is a fraction of the video's width; x, y are 0..1. */
    fun ink(kind: Int, color: Int, width: Float, x: Float, y: Float): ByteArray =
        ByteBuffer.allocate(20)
            .put(kind.toByte())
            .put((color shr 16).toByte())
            .put((color shr 8).toByte())
            .put(color.toByte())
            .put((color ushr 24).toByte())
            .put(0).put(0).put(0)
            .putFloat(width)
            .putFloat(x)
            .putFloat(y)
            .array()

    fun u64(value: Long): ByteArray = ByteBuffer.allocate(8).putLong(value).array()

    fun readU64(payload: ByteArray): Long = ByteBuffer.wrap(payload).getLong()

    /** JSON for the Hello message. Built by hand to avoid a JSON dependency. */
    class HelloInfo(
        val deviceName: String,
        val width: Int,
        val height: Int,
        val densityDpi: Int,
        /** Data-use cap for video; null lets the PC decide. */
        val maxBitrateKbps: Int? = null,
        val maxFps: Int? = null,
    )

    fun hello(
        info: HelloInfo, token: String?, pair: Boolean, deviceKey: String? = null, purpose: String? = null,
    ): ByteArray {
        val o = org.json.JSONObject()
            .put("protocol_version", VERSION)
            .put("device_name", info.deviceName)
            .put("screen_width", info.width)
            .put("screen_height", info.height)
            .put("density_dpi", info.densityDpi)
            .put("pair", pair)
        if (token != null) o.put("token", token)
        info.maxBitrateKbps?.let { o.put("max_bitrate_kbps", it) }
        info.maxFps?.let { o.put("max_fps", it) }
        if (deviceKey != null) o.put("device_key", deviceKey)
        // A screen connection says that we open a file link when asked.
        if (purpose != null) o.put("purpose", purpose) else o.put("file_link", true)
        return o.toString().toByteArray(Charsets.UTF_8)
    }

    /**
     * Merges queued input that the PC would otherwise replay one by one:
     * consecutive mouse moves and wheel steps, and finger moves of the same
     * finger. Only happens when messages pile up faster than the network
     * sends them, so the PC always gets the latest position with fewer bytes.
     * Pen samples and presses are never merged.
     */
    fun coalesce(batch: List<Frame>): List<Frame> {
        val out = ArrayList<Frame>(batch.size)
        for (f in batch) {
            val last = out.lastOrNull()
            if (f.type == MOUSE && last != null && last.type == MOUSE && f.payload.size == 16 && last.payload.size == 16) {
                val kind = f.payload[0].toInt()
                if (kind == last.payload[0].toInt()) {
                    val a = ByteBuffer.wrap(last.payload)
                    val b = ByteBuffer.wrap(f.payload)
                    when (kind) {
                        MOUSE_MOVE_ABSOLUTE -> { out[out.size - 1] = f; continue }
                        MOUSE_MOVE_RELATIVE -> {
                            out[out.size - 1] = Frame(MOUSE, mouse(kind, 0, a.getFloat(4) + b.getFloat(4), a.getFloat(8) + b.getFloat(8), 0f))
                            continue
                        }
                        MOUSE_WHEEL, MOUSE_HWHEEL -> {
                            out[out.size - 1] = Frame(MOUSE, mouse(kind, 0, 0f, 0f, a.getFloat(12) + b.getFloat(12)))
                            continue
                        }
                    }
                }
            }
            if (isFingerMove(f)) {
                // Moves of different fingers can be reordered; find this finger's last move.
                var i = out.size - 1
                var replaced = false
                while (i >= 0 && isFingerMove(out[i])) {
                    if (out[i].payload[1] == f.payload[1]) { out[i] = f; replaced = true; break }
                    i--
                }
                if (replaced) continue
            }
            out.add(f)
        }
        return out
    }

    private fun isFingerMove(f: Frame) =
        f.type == TOUCH && f.payload.size == 16 && f.payload[0].toInt() == TOUCH_MOVE && f.payload[2].toInt() == TOOL_FINGER
}
