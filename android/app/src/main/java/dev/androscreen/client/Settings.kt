package dev.androscreen.client

import android.content.Context

/** User preferences, stored in SharedPreferences. */
class Settings(context: Context) {
    private val prefs = context.getSharedPreferences("androscreen", Context.MODE_PRIVATE)

    enum class InputMode(val label: String) { TOUCH("Touch"), MOUSE("Mouse"), TRACKPAD("Trackpad") }

    var inputMode: InputMode
        get() = runCatching { InputMode.valueOf(prefs.getString("input_mode", "TOUCH")!!) }
            .getOrDefault(InputMode.TOUCH)
        set(v) = prefs.edit().putString("input_mode", v.name).apply()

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
