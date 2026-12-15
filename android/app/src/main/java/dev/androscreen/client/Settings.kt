package dev.androscreen.client

import android.content.Context

/** User preferences, stored in SharedPreferences. */
class Settings(context: Context) {
    private val prefs = context.getSharedPreferences("androscreen", Context.MODE_PRIVATE)

    /** Fingers work as a laptop trackpad (default) or as a touchscreen. The pen is always a pen. */
    enum class InputMode(val label: String) { TRACKPAD("Trackpad"), TOUCH("Touch") }

    /** How the screen stands: sideways (default), upright, or turning with the device. */
    enum class Orientation(val label: String) { LANDSCAPE("Landscape"), PORTRAIT("Portrait"), AUTO("Auto-rotate") }

    var orientation: Orientation
        get() = runCatching { Orientation.valueOf(prefs.getString("orientation", "LANDSCAPE")!!) }
            .getOrDefault(Orientation.LANDSCAPE)
        set(v) = prefs.edit().putString("orientation", v.name).apply()

    var inputMode: InputMode
        get() = runCatching { InputMode.valueOf(prefs.getString("input_mode_v2", "TRACKPAD")!!) }
            .getOrDefault(InputMode.TRACKPAD)
        set(v) = prefs.edit().putString("input_mode_v2", v.name).apply()

    /** How much data the video may use. Null values let the PC's setting decide. */
    enum class Quality(val label: String, val maxKbps: Int?, val maxFps: Int?) {
        SAVER("Data saver: about 1.5 Mbit/s at most, 24 fps", 1500, 24),
        BALANCED("Balanced: about 4 Mbit/s at most", 4000, null),
        BEST("Best: whatever the PC allows", null, null),
    }

    var quality: Quality
        get() = runCatching { Quality.valueOf(prefs.getString("quality", "BALANCED")!!) }
            .getOrDefault(Quality.BALANCED)
        set(v) = prefs.edit().putString("quality", v.name).apply()

    /** What the S Pen's side button does while the pen touches the screen. */
    enum class PenTouchButton(val label: String) {
        RIGHT_CLICK("Right-click (Windows pen button)"),
        ERASER("Eraser"),
        NOTHING("Nothing"),
    }

    /** What a click of the side button does while the pen hovers. */
    enum class PenHoverButton(val label: String) {
        RIGHT_CLICK("Right-click"),
        UNDO("Undo (Ctrl+Z)"),
        MIDDLE_CLICK("Middle-click"),
        DRAW("Draw over the screen (on/off)"),
        NOTHING("Nothing"),
    }

    var penTouchButton: PenTouchButton
        get() = runCatching { PenTouchButton.valueOf(prefs.getString("pen_touch", "RIGHT_CLICK")!!) }
            .getOrDefault(PenTouchButton.RIGHT_CLICK)
        set(v) = prefs.edit().putString("pen_touch", v.name).apply()

    var penHoverButton: PenHoverButton
        get() = runCatching { PenHoverButton.valueOf(prefs.getString("pen_hover", "RIGHT_CLICK")!!) }
            .getOrDefault(PenHoverButton.RIGHT_CLICK)
        set(v) = prefs.edit().putString("pen_hover", v.name).apply()

    /** 0.5 (slow) to 3.0 (fast). */
    var trackpadSpeed: Float
        get() = prefs.getFloat("trackpad_speed", 1.5f)
        set(v) = prefs.edit().putFloat("trackpad_speed", v).apply()

    var showStats: Boolean
        get() = prefs.getBoolean("show_stats", true)
        set(v) = prefs.edit().putBoolean("show_stats", v).apply()

    /** Shrink to a floating window when leaving the app while connected. */
    var autoPip: Boolean
        get() = prefs.getBoolean("auto_pip", true)
        set(v) = prefs.edit().putBoolean("auto_pip", v).apply()

    /** Connect to the last PC when the app opens. */
    var autoConnect: Boolean
        get() = prefs.getBoolean("auto_connect", false)
        set(v) = prefs.edit().putBoolean("auto_connect", v).apply()

    /** Keep the tablet's and the PC's clipboards in step. */
    var shareClipboard: Boolean
        get() = prefs.getBoolean("share_clipboard", true)
        set(v) = prefs.edit().putBoolean("share_clipboard", v).apply()

    /** Try again by itself when Wi-Fi or USB drops. */
    /** Offer tools for the app in front on the PC, and open the presenter bar for slide shows. */
    var adaptToApp: Boolean
        get() = prefs.getBoolean("adapt_to_app", true)
        set(v) = prefs.edit().putBoolean("adapt_to_app", v).apply()

    /** A paired PC's network card addresses, for Wake-on-LAN. */
    fun wakeMacs(fingerprint: String): List<String> =
        prefs.getString("wake_$fingerprint", null)?.split(',')?.filter { it.isNotBlank() }.orEmpty()

    fun setWakeMacs(fingerprint: String, macs: List<String>) =
        prefs.edit().putString("wake_$fingerprint", macs.take(4).joinToString(",")).apply()

    /** A paired PC's cloud relay (https://…), or null. */
    fun relay(fingerprint: String): String? = prefs.getString("relay_$fingerprint", null)

    fun setRelay(fingerprint: String, url: String?) {
        val e = prefs.edit()
        if (url.isNullOrBlank() || !url.startsWith("https://")) e.remove("relay_$fingerprint")
        else e.putString("relay_$fingerprint", url)
        e.apply()
    }

    /** Play the PC's sound on the tablet. */
    var pcSound: Boolean
        get() = prefs.getBoolean("pc_sound", false)
        set(v) = prefs.edit().putBoolean("pc_sound", v).apply()

    /** While the PC's sound plays here, mute the PC's own speakers. */
    var mutePcSpeakers: Boolean
        get() = prefs.getBoolean("mute_pc_speakers", true)
        set(v) = prefs.edit().putBoolean("mute_pc_speakers", v).apply()

    /** The tablet's volume buttons change the PC's volume while the app is open. */
    var volumeKeysToPc: Boolean
        get() = prefs.getBoolean("volume_keys_pc", true)
        set(v) = prefs.edit().putBoolean("volume_keys_pc", v).apply()

    var autoReconnect: Boolean
        get() = prefs.getBoolean("auto_reconnect", true)
        set(v) = prefs.edit().putBoolean("auto_reconnect", v).apply()

    var manualAddress: String
        get() = prefs.getString("host", "127.0.0.1") ?: "127.0.0.1"
        set(v) = prefs.edit().putString("host", v).apply()

    data class LastPc(val address: String, val port: Int, val name: String, val fingerprint: String? = null)

    /** Where a paired PC can be reached from the internet (from its QR code). */
    fun internetAddresses(fingerprint: String): List<QrLink.Endpoint> =
        prefs.getString("internet_$fingerprint", null)?.split(',')
            ?.mapNotNull { QrLink.Endpoint.parse(it) }.orEmpty()

    fun setInternetAddresses(fingerprint: String, list: List<QrLink.Endpoint>) {
        val e = prefs.edit()
        if (list.isEmpty()) e.remove("internet_$fingerprint")
        else e.putString("internet_$fingerprint", list.joinToString(","))
        e.apply()
    }

    var lastPc: LastPc?
        get() {
            val a = prefs.getString("last_address", null) ?: return null
            return LastPc(a, prefs.getInt("last_port", Protocol.DEFAULT_PORT), prefs.getString("last_name", a) ?: a,
                prefs.getString("last_fingerprint", null))
        }
        set(v) {
            val e = prefs.edit()
            if (v == null) e.remove("last_address") else {
                e.putString("last_address", v.address).putInt("last_port", v.port).putString("last_name", v.name)
                if (v.fingerprint == null) e.remove("last_fingerprint") else e.putString("last_fingerprint", v.fingerprint)
            }
            e.apply()
        }
}
