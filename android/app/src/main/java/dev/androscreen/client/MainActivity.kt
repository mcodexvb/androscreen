package dev.androscreen.client

import android.app.Activity
import android.content.Context
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.util.DisplayMetrics
import android.view.Gravity
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * One screen: a connect panel, and a full-screen video surface once connected.
 *
 * USB: run `androscreen --adb` on the PC and tap Connect with host 127.0.0.1.
 * Wi-Fi: run `androscreen --bind 0.0.0.0` and enter the PC's IP address.
 */
class MainActivity : Activity(), StreamClient.Listener {
    private lateinit var root: FrameLayout
    private lateinit var surfaceView: SurfaceView
    private lateinit var panel: LinearLayout
    private lateinit var hostField: EditText
    private lateinit var status: TextView
    private lateinit var stats: TextView

    private var client: StreamClient? = null
    private lateinit var pcList: LinearLayout
    private lateinit var panelScroll: android.widget.ScrollView
    private val paired by lazy { PairedHosts(this) }
    @Volatile private var surface: Surface? = null
    private var surfaceReady = CountDownLatch(1)
    private var videoWidth = 0
    private var videoHeight = 0

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        // Draw under the status and navigation bars (and any camera cutout), so
        // the video can use every pixel once the bars are hidden.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            window.setDecorFitsSystemWindows(false)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        buildUi()
        setContentView(root)
        // Re-fit the video whenever the available area changes (bars hidden, rotation).
        root.addOnLayoutChangeListener { _, l, t, r, b, ol, ot, or_, ob ->
            if (videoWidth > 0 && (r - l != or_ - ol || b - t != ob - ot)) root.post { layoutSurface() }
        }
        scan()
    }

    private fun buildUi() {
        val dp = resources.displayMetrics.density
        root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }

        surfaceView = SurfaceView(this).apply { visibility = View.GONE }
        surfaceView.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {
                surface = holder.surface
                surfaceReady.countDown()
            }
            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}
            override fun surfaceDestroyed(holder: SurfaceHolder) {
                surface = null
                // The decoder cannot outlive its surface; drop the connection.
                disconnect()
            }
        })
        surfaceView.setOnTouchListener { v, e -> onSurfaceTouch(v, e) }
        surfaceView.setOnHoverListener { v, e -> onSurfaceHover(v, e) }
        root.addView(surfaceView, FrameLayout.LayoutParams(0, 0, Gravity.CENTER))

        stats = TextView(this).apply {
            setTextColor(Color.argb(160, 255, 255, 255))
            textSize = 11f
            setPadding((8 * dp).toInt(), (4 * dp).toInt(), 0, 0)
        }
        root.addView(stats, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.START))

        val prefs = getSharedPreferences("androscreen", Context.MODE_PRIVATE)
        panel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding((24 * dp).toInt(), (24 * dp).toInt(), (24 * dp).toInt(), (24 * dp).toInt())
        }
        panel.addView(TextView(this).apply {
            text = getString(R.string.app_name)
            textSize = 24f
            setTextColor(Color.WHITE)
        })
        panel.addView(TextView(this).apply {
            text = "PCs on this Wi-Fi:"
            setTextColor(Color.LTGRAY)
            setPadding(0, (12 * dp).toInt(), 0, (4 * dp).toInt())
        })
        pcList = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        panel.addView(pcList)
        panel.addView(Button(this).apply {
            text = "Search again"
            setOnClickListener { scan() }
        })
        panel.addView(TextView(this).apply {
            text = "Or type an address (USB with \"androscreen --adb\": 127.0.0.1):"
            setTextColor(Color.LTGRAY)
            setPadding(0, (12 * dp).toInt(), 0, (4 * dp).toInt())
        })
        hostField = EditText(this).apply {
            setText(prefs.getString("host", "127.0.0.1"))
            hint = "PC address (host or host:port)"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setTextColor(Color.WHITE)
            setHintTextColor(Color.GRAY)
            isSingleLine = true
        }
        panel.addView(hostField, LinearLayout.LayoutParams((320 * dp).toInt(), ViewGroup.LayoutParams.WRAP_CONTENT))
        panel.addView(Button(this).apply {
            text = "Connect"
            setOnClickListener {
                prefs.edit().putString("host", hostField.text.toString().trim()).apply()
                val (h, p) = parseAddress(hostField.text.toString())
                connect(h, p)
            }
        })
        status = TextView(this).apply {
            setTextColor(Color.rgb(255, 160, 160))
            setPadding(0, (8 * dp).toInt(), 0, 0)
        }
        panel.addView(status)
        panelScroll = android.widget.ScrollView(this).apply { addView(panel) }
        root.addView(panelScroll, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER))
    }

    private fun connect(host: String, port: Int) {
        if (client != null) return
        val size = screenSize()
        val info = Protocol.HelloInfo(
            "${Build.MANUFACTURER} ${Build.MODEL}", size.first, size.second, resources.displayMetrics.densityDpi)
        status.text = "Connecting to $host:$port…"
        surfaceReady = CountDownLatch(1)
        client = StreamClient(host, port, info, paired, this).also { it.start() }
    }

    /** Looks for PCs on the network and lists them as buttons. */
    private fun scan() {
        pcList.removeAllViews()
        pcList.addView(TextView(this).apply { text = "Searching…"; setTextColor(Color.GRAY) })
        Thread {
            val found = try { Discovery.scan() } catch (e: Exception) { emptyList() }
            runOnUiThread { showFound(found) }
        }.start()
    }

    private fun showFound(found: List<Discovery.Found>) {
        pcList.removeAllViews()
        if (found.isEmpty()) {
            pcList.addView(TextView(this).apply {
                text = "None found. Is AndroScreen running on the PC, on the same Wi-Fi?"
                setTextColor(Color.GRAY)
            })
            return
        }
        for (f in found) {
            val isPaired = paired.get(f.fingerprint) != null
            pcList.addView(Button(this).apply {
                text = if (isPaired) "${f.name}  ·  paired" else "${f.name}  ·  new"
                setOnClickListener { connect(f.address, f.port) }
            })
        }
    }

    // --- pairing (called on the client's thread) ---

    override fun confirmPairing(code: String, identityChanged: Boolean): Boolean {
        val answer = java.util.concurrent.SynchronousQueue<Boolean>()
        runOnUiThread {
            val warning = if (identityChanged) {
                "\n\nWarning: a different PC used to answer at this address. Only continue if you reinstalled AndroScreen on it."
            } else ""
            android.app.AlertDialog.Builder(this)
                .setTitle("Pair with this PC?")
                .setMessage("Check that the PC shows the same code:\n\n$code$warning")
                .setCancelable(false)
                .setPositiveButton("Codes match") { _, _ -> answer.offer(true) }
                .setNegativeButton("Cancel") { _, _ -> answer.offer(false) }
                .show()
                .findViewById<TextView>(android.R.id.message)?.textSize = 22f
            status.text = "Confirm the code on both the tablet and the PC"
        }
        return answer.poll(130, TimeUnit.SECONDS) ?: false
    }

    override fun onPaired(hostName: String) {
        runOnUiThread { status.text = "Paired with $hostName" }
    }

    private fun disconnect() {
        client?.stop()
        client = null
    }

    private fun parseAddress(text: String): Pair<String, Int> {
        val t = text.trim().ifEmpty { "127.0.0.1" }
        val colon = t.lastIndexOf(':')
        if (colon > 0 && !t.contains("]") && t.count { it == ':' } == 1) {
            val port = t.substring(colon + 1).toIntOrNull()
            if (port != null) return t.substring(0, colon) to port
        }
        return t to Protocol.DEFAULT_PORT
    }

    /** Full physical screen size in the current (landscape) orientation. */
    private fun screenSize(): Pair<Int, Int> {
        val (w, h) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val b = windowManager.maximumWindowMetrics.bounds
            b.width() to b.height()
        } else {
            val m = DisplayMetrics()
            @Suppress("DEPRECATION")
            windowManager.defaultDisplay.getRealMetrics(m)
            m.widthPixels to m.heightPixels
        }
        return maxOf(w, h) to minOf(w, h)
    }

    // --- StreamClient.Listener (background threads) ---

    override fun onStreamConfig(width: Int, height: Int) {
        runOnUiThread {
            videoWidth = width
            videoHeight = height
            panelScroll.visibility = View.GONE
            enterImmersive()
            layoutSurface()
            surfaceView.visibility = View.VISIBLE
        }
    }

    override fun awaitSurface(): Surface? {
        surfaceReady.await(5, TimeUnit.SECONDS)
        return surface
    }

    override fun onRoundTrip(ms: Long) {
        runOnUiThread { stats.text = "${videoWidth}x$videoHeight · ${ms} ms round trip" }
    }

    override fun onDisconnected(error: Throwable?) {
        runOnUiThread {
            client = null
            surfaceView.visibility = View.GONE
            stats.text = ""
            panelScroll.visibility = View.VISIBLE
            status.text = if (error != null) "Disconnected: ${error.message ?: error.javaClass.simpleName}" else "Disconnected"
        }
    }

    // --- layout and input ---

    override fun onConfigurationChanged(newConfig: android.content.res.Configuration) {
        super.onConfigurationChanged(newConfig)
        if (videoWidth > 0) root.post { layoutSurface() }
    }

    /** Letterbox the video so it keeps its aspect ratio. */
    private fun layoutSurface() {
        val rw = root.width.takeIf { it > 0 } ?: screenSize().first
        val rh = root.height.takeIf { it > 0 } ?: screenSize().second
        val scale = minOf(rw.toFloat() / videoWidth, rh.toFloat() / videoHeight)
        val lp = surfaceView.layoutParams as FrameLayout.LayoutParams
        lp.width = (videoWidth * scale).toInt()
        lp.height = (videoHeight * scale).toInt()
        lp.gravity = Gravity.CENTER
        surfaceView.layoutParams = lp
    }

    private fun onSurfaceTouch(v: View, e: MotionEvent): Boolean {
        val c = client ?: return false
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN ->
                sendPointer(c, v, e, e.actionIndex, Protocol.TOUCH_DOWN)
            MotionEvent.ACTION_MOVE -> for (i in 0 until e.pointerCount) sendPointer(c, v, e, i, Protocol.TOUCH_MOVE)
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP ->
                sendPointer(c, v, e, e.actionIndex, Protocol.TOUCH_UP)
            MotionEvent.ACTION_CANCEL -> for (i in 0 until e.pointerCount) sendPointer(c, v, e, i, Protocol.TOUCH_CANCEL)
        }
        return true
    }

    /** Pen hovering above the screen (S Pen and other active styluses). */
    private fun onSurfaceHover(v: View, e: MotionEvent): Boolean {
        val c = client ?: return false
        if (!isPen(e, 0)) return false
        when (e.actionMasked) {
            MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE ->
                sendPointer(c, v, e, 0, Protocol.TOUCH_HOVER_MOVE)
            MotionEvent.ACTION_HOVER_EXIT -> sendPointer(c, v, e, 0, Protocol.TOUCH_HOVER_EXIT)
            else -> return false
        }
        return true
    }

    private fun isPen(e: MotionEvent, i: Int): Boolean {
        val t = e.getToolType(i)
        return t == MotionEvent.TOOL_TYPE_STYLUS || t == MotionEvent.TOOL_TYPE_ERASER
    }

    private fun sendPointer(c: StreamClient, v: View, e: MotionEvent, i: Int, action: Int) {
        val tool = when (e.getToolType(i)) {
            MotionEvent.TOOL_TYPE_STYLUS -> Protocol.TOOL_PEN
            MotionEvent.TOOL_TYPE_ERASER -> Protocol.TOOL_ERASER
            else -> Protocol.TOOL_FINGER
        }
        val buttons = if ((e.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY) != 0) Protocol.BUTTON_BARREL else 0
        val x = (e.getX(i) / v.width).coerceIn(0f, 1f)
        val y = (e.getY(i) / v.height).coerceIn(0f, 1f)
        c.sendTouch(action, e.getPointerId(i) and 0xff, tool, buttons, x, y, e.getPressure(i).coerceIn(0f, 1f))
    }

    private fun enterImmersive() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            window.insetsController?.let {
                it.hide(WindowInsets.Type.systemBars())
                it.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            }
        } else {
            @Suppress("DEPRECATION")
            window.decorView.systemUiVisibility = (View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                or View.SYSTEM_UI_FLAG_FULLSCREEN
                or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN)
        }
    }

    override fun onDestroy() {
        disconnect()
        super.onDestroy()
    }
}
