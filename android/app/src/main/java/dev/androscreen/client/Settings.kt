package dev.androscreen.client

import android.content.Context

/** User preferences, stored in SharedPreferences. */
class Settings(context: Context) {
    private val prefs = context.getSharedPreferences("androscreen", Context.MODE_PRIVATE)

    /** Fingers work as a laptop trackpad (default) or as a touchscreen. The pen is always a pen. */
    enum class InputMode(val label: String) { TRACKPAD("Trackpad"), TOUCH("Touch") }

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

    /** Try again by itself when Wi-Fi or USB drops. */
    var autoReconnect: Boolean
        get() = prefs.getBoolean("auto_reconnect", true)
        set(v) = prefs.edit().putBoolean("auto_reconnect", v).apply()

    var manualAddress: String
        get() = prefs.getString("host", "127.0.0.1") ?: "127.0.0.1"
        set(v) = prefs.edit().putString("host", v).apply()

    data class LastPc(val address: String, val port: Int, val name: String)

    var lastPc: LastPc?
        get() {
            val a = prefs.getString("last_address", null) ?: return null
            return LastPc(a, prefs.getInt("last_port", Protocol.DEFAULT_PORT), prefs.getString("last_name", a) ?: a)
        }
        set(v) {
            val e = prefs.edit()
            if (v == null) e.remove("last_address") else {
                e.putString("last_address", v.address).putInt("last_port", v.port).putString("last_name", v.name)
            }
            e.apply()
        }
}
