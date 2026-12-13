package dev.androscreen.client

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.app.PictureInPictureParams
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.util.DisplayMetrics
import android.util.Rational
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.SeekBar
import android.widget.TextView
import java.util.concurrent.SynchronousQueue
import java.util.concurrent.TimeUnit

/**
 * The connect screen, and the PC's screen once connected.
 *
 * The connection itself lives in [Session], so it survives leaving the app,
 * picture-in-picture and rotation. This screen only shows it.
 */
class MainActivity : Activity(), Session.Ui {
    private lateinit var settings: Settings
    private val paired by lazy { PairedHosts(this) }
    private val handler = Handler(Looper.getMainLooper())
    private val dp get() = resources.displayMetrics.density

    private lateinit var root: FrameLayout
    private lateinit var surfaceView: SurfaceView
    private lateinit var keyboard: KeyboardInput
    private lateinit var stats: TextView
    private lateinit var banner: LinearLayout
    private lateinit var bannerText: TextView
    private lateinit var handle: TextView
    private lateinit var toolbar: LinearLayout
    private val modeButtons = mutableMapOf<Settings.InputMode, Button>()

    private lateinit var panelScroll: ScrollView
    private lateinit var lastPcBox: LinearLayout
    private lateinit var pcList: LinearLayout
    private lateinit var hostField: EditText
    private lateinit var status: TextView
    private lateinit var cancelButton: Button

    private lateinit var gestures: Gestures
    private var inputMode = Settings.InputMode.TOUCH
    private var inPip = false
    private var lastRtt = -1L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Session.init(this)
        settings = Settings(this)
        inputMode = settings.inputMode
        // Draw under the status and navigation bars (and any camera cutout), so
        // the video can use every pixel once the bars are hidden.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            @Suppress("DEPRECATION")
            window.setDecorFitsSystemWindows(false)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        gestures = Gestures(MouseOut, HandlerScheduler(handler), dp)
        gestures.speed = settings.trackpadSpeed
        buildUi()
        setContentView(root)
        // Re-fit the video whenever the available area changes (bars, rotation, picture-in-picture).
        root.addOnLayoutChangeListener { _, l, t, r, b, ol, ot, or_, ob ->
            if (r - l != or_ - ol || b - t != ob - ot) root.post { layoutSurface() }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            root.setOnApplyWindowInsetsListener { v, insets ->
                keyboard.isShowing = insets.isVisible(WindowInsets.Type.ime())
                v.onApplyWindowInsets(insets)
            }
        }
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT,
            ) { onBack() }
        }

        val last = settings.lastPc
        if (savedInstanceState == null && Session.state == Session.State.IDLE && settings.autoConnect && last != null) {
            connect(last.address, last.port)
        }
        if (Session.state == Session.State.IDLE) scan()
    }

    override fun onStart() {
        super.onStart()
        Session.ui = this
        refresh()
    }

    override fun onStop() {
        if (Session.ui === this) Session.ui = null
        super.onStop()
    }

    // --- building the screen ---

    private fun px(v: Float) = (v * dp).toInt()

    private fun rounded(color: Int, radiusDp: Float) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = radiusDp * dp
    }

    private fun button(label: String, color: Int = SURFACE_2, onClick: () -> Unit) = Button(this).apply {
        text = label
        isAllCaps = false
        setTextColor(Color.WHITE)
        textSize = 15f
        background = rounded(color, 10f)
        minHeight = px(44f)
        setPadding(px(16f), 0, px(16f), 0)
        setOnClickListener { onClick() }
    }

    private fun label(text: String, size: Float = 14f, color: Int = TEXT_DIM) = TextView(this).apply {
        this.text = text
        textSize = size
        setTextColor(color)
    }

    private fun spaced(width: Int = ViewGroup.LayoutParams.MATCH_PARENT, top: Float = 8f) =
        LinearLayout.LayoutParams(width, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = px(top) }

    private fun buildUi() {
        root = FrameLayout(this).apply { setBackgroundColor(BACKGROUND) }

        surfaceView = SurfaceView(this).apply { visibility = View.GONE }
        surfaceView.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {
                Session.client?.decoder?.attach(holder.surface)
            }
            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                gestures.setSize(width, height)
            }
            override fun surfaceDestroyed(holder: SurfaceHolder) {
                // Minimized or hidden: keep the connection, stop decoding.
                Session.client?.decoder?.detach()
            }
        })
        surfaceView.setOnTouchListener { v, e -> onSurfaceTouch(v, e) }
        surfaceView.setOnHoverListener { v, e -> onSurfaceHover(v, e) }
        root.addView(surfaceView, FrameLayout.LayoutParams(0, 0, Gravity.CENTER))

        keyboard = KeyboardInput(this) { Session.client }
        root.addView(keyboard, FrameLayout.LayoutParams(1, 1, Gravity.BOTTOM or Gravity.START))

        stats = label("", 11f, Color.argb(170, 255, 255, 255)).apply {
            setPadding(px(10f), px(6f), px(10f), px(6f))
        }
        root.addView(stats, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.START))

        buildBanner()
        buildToolbar()
        buildPanel()
    }

    private fun buildBanner() {
        banner = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = rounded(Color.argb(230, 31, 41, 55), 14f)
            setPadding(px(16f), px(8f), px(8f), px(8f))
            visibility = View.GONE
        }
        bannerText = label("", 14f, Color.WHITE)
        banner.addView(bannerText)
        banner.addView(button("Cancel") { Session.disconnect() }, LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, px(40f)).apply { marginStart = px(12f) })
        root.addView(banner, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.TOP or Gravity.CENTER_HORIZONTAL).apply { topMargin = px(16f) })
    }

    private fun buildToolbar() {
        handle = TextView(this).apply {
            text = "•••"
            gravity = Gravity.CENTER
            setTextColor(Color.WHITE)
            textSize = 12f
            background = rounded(Color.argb(140, 31, 41, 55), 12f)
            alpha = 0.8f
            visibility = View.GONE
            contentDescription = "Show toolbar"
            setOnClickListener { showToolbar() }
        }
        root.addView(handle, FrameLayout.LayoutParams(px(64f), px(24f),
            Gravity.TOP or Gravity.CENTER_HORIZONTAL).apply { topMargin = px(4f) })

        toolbar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = rounded(Color.argb(235, 17, 24, 39), 16f)
            setPadding(px(8f), px(8f), px(8f), px(8f))
            visibility = View.GONE
        }
        fun add(v: View, gap: Float = 6f) = toolbar.addView(v, LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, px(40f)).apply { marginEnd = px(gap) })

        for (m in Settings.InputMode.entries) {
            val b = button(m.label) { setInputMode(m); showToolbar() }
            modeButtons[m] = b
            add(b, if (m == Settings.InputMode.TRACKPAD) 16f else 4f)
        }
        add(button("Keyboard") { keyboard.toggle(); hideToolbar() })
        add(button("Minimize") { minimize() })
        add(button("Settings") { hideToolbar(); showSettings() })
        add(button("Disconnect", DANGER) { hideToolbar(); Session.disconnect() }, 0f)
        root.addView(toolbar, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.TOP or Gravity.CENTER_HORIZONTAL).apply { topMargin = px(8f) })
    }

    private fun buildPanel() {
        val panel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(px(28f), px(28f), px(28f), px(28f))
        }
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        header.addView(ImageView(this).apply { setImageResource(R.mipmap.ic_launcher) },
            LinearLayout.LayoutParams(px(56f), px(56f)))
        val titles = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(px(14f), 0, 0, 0)
        }
        titles.addView(label(getString(R.string.app_name), 26f, Color.WHITE).apply { typeface = Typeface.DEFAULT_BOLD })
        titles.addView(label("Use this tablet as a screen for your PC", 14f))
        header.addView(titles)
        panel.addView(header)

        lastPcBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        panel.addView(lastPcBox, spaced(top = 20f))

        panel.addView(label("PCs on this network", 13f).apply { typeface = Typeface.DEFAULT_BOLD }, spaced(top = 20f))
        pcList = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        panel.addView(pcList, spaced(top = 4f))
        panel.addView(button("Search again") { scan() }, spaced(ViewGroup.LayoutParams.WRAP_CONTENT))

        panel.addView(label("Or type the PC's address (USB: 127.0.0.1)", 13f).apply { typeface = Typeface.DEFAULT_BOLD },
            spaced(top = 20f))
        val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        hostField = EditText(this).apply {
            setText(settings.manualAddress)
            hint = "192.168.1.20"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setTextColor(Color.WHITE)
            setHintTextColor(Color.GRAY)
            isSingleLine = true
        }
        row.addView(hostField, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        row.addView(button("Connect", ACCENT) {
            settings.manualAddress = hostField.text.toString().trim()
            val (h, p) = parseAddress(hostField.text.toString())
            connect(h, p)
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, px(44f)).apply { marginStart = px(8f) })
        panel.addView(row, spaced(top = 4f))

        status = label("", 14f, Color.rgb(252, 165, 165))
        panel.addView(status, spaced(top = 16f))
        cancelButton = button("Cancel") { Session.disconnect("Cancelled") }
        panel.addView(cancelButton, spaced(ViewGroup.LayoutParams.WRAP_CONTENT))

        panel.addView(button("Settings") { showSettings() }, spaced(ViewGroup.LayoutParams.WRAP_CONTENT, 24f))

        panelScroll = ScrollView(this).apply { addView(panel) }
        root.addView(panelScroll, FrameLayout.LayoutParams(
            px(480f).coerceAtMost(resources.displayMetrics.widthPixels),
            ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER))
    }

    private fun refreshLastPc() {
        lastPcBox.removeAllViews()
        val last = settings.lastPc ?: return
        lastPcBox.addView(label("Last used", 13f).apply { typeface = Typeface.DEFAULT_BOLD })
        lastPcBox.addView(button("Connect to ${last.name}", ACCENT) { connect(last.address, last.port) },
            spaced(top = 4f))
    }

    // --- state ---

    /** Shows whatever [Session] is doing now. */
    private fun refresh() {
        val s = Session.state
        val live = s == Session.State.STREAMING || s == Session.State.RECONNECTING
        panelScroll.visibility = if (live) View.GONE else View.VISIBLE
        surfaceView.visibility = if (live) View.VISIBLE else View.GONE
        handle.visibility = if (live && !inPip && toolbar.visibility != View.VISIBLE) View.VISIBLE else View.GONE
        if (!live || inPip) toolbar.visibility = View.GONE
        stats.visibility = if (live && !inPip && settings.showStats) View.VISIBLE else View.GONE
        banner.visibility = if (s == Session.State.RECONNECTING && !inPip) View.VISIBLE else View.GONE
        bannerText.text = "${Session.message}. Reconnecting" +
            (if (Session.retryIn > 0) " in ${Session.retryIn} s…" else "…")
        status.text = when (s) {
            Session.State.CONNECTING -> Session.message
            Session.State.IDLE -> Session.message
            else -> ""
        }
        status.setTextColor(if (s == Session.State.CONNECTING) TEXT_DIM else Color.rgb(252, 165, 165))
        cancelButton.visibility = if (s == Session.State.CONNECTING) View.VISIBLE else View.GONE
        if (live) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            enterImmersive()
            layoutSurface()
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            if (keyboard.isShowing) keyboard.hide()
            refreshLastPc()
        }
        updateModeButtons()
        updateStats()
        updatePip()
    }

    override fun onStateChanged() {
        val wasIdle = panelScroll.visibility == View.VISIBLE
        refresh()
        if (Session.state == Session.State.IDLE && !wasIdle) scan()
    }

    override fun onVideoSize(width: Int, height: Int) {
        refresh()
        // A new connection (or reconnection) needs the surface we already have.
        val holder = surfaceView.holder
        if (holder.surface?.isValid == true) Session.client?.decoder?.attach(holder.surface)
    }

    override fun onRoundTrip(ms: Long) {
        lastRtt = ms
        updateStats()
    }

    private fun updateStats() {
        val parts = mutableListOf<String>()
        if (Session.videoWidth > 0) parts += "${Session.videoWidth}×${Session.videoHeight}"
        if (lastRtt >= 0) parts += "$lastRtt ms"
        parts += inputMode.label
        stats.text = parts.joinToString("  ·  ")
    }

    private fun connect(host: String, port: Int) {
        if (Session.client != null) return
        askForNotifications()
        val size = screenSize()
        val q = settings.quality
        val info = Protocol.HelloInfo(
            "${Build.MANUFACTURER} ${Build.MODEL}", size.first, size.second, resources.displayMetrics.densityDpi,
            q.maxKbps, q.maxFps)
        lastRtt = -1
        Session.connect(host, port, info)
    }

    /** The connection notification has the Disconnect button; Android 13+ asks first. */
    private fun askForNotifications() {
        if (Build.VERSION.SDK_INT < 33) return
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) return
        val prefs = getSharedPreferences("androscreen", MODE_PRIVATE)
        if (prefs.getBoolean("asked_notifications", false)) return
        prefs.edit().putBoolean("asked_notifications", true).apply()
        requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
    }

    /** Looks for PCs on the network and lists them as buttons. */
    private fun scan() {
        pcList.removeAllViews()
        pcList.addView(label("Searching…"))
        Thread {
            val found = try { Discovery.scan(applicationContext) } catch (e: Exception) { emptyList() }
            runOnUiThread { showFound(found) }
        }.start()
    }

    private fun showFound(found: List<Discovery.Found>) {
        pcList.removeAllViews()
        if (found.isEmpty()) {
            pcList.addView(label("None found. Is AndroScreen running on the PC, on the same Wi-Fi?"))
            return
        }
        for (f in found) {
            val isPaired = paired.get(f.fingerprint) != null
            pcList.addView(button(if (isPaired) "${f.name}  ·  paired" else "${f.name}  ·  new pairing") {
                connect(f.address, f.port)
            }, spaced(top = 4f))
        }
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

    // --- pairing (called on the connection thread) ---

    override fun confirmPairing(code: String, identityChanged: Boolean): Boolean {
        val answer = SynchronousQueue<Boolean>()
        runOnUiThread {
            val warning = if (identityChanged) {
                "\n\nWarning: a different PC used to answer at this address. Only continue if you reinstalled AndroScreen on it."
            } else ""
            AlertDialog.Builder(this)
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

    // --- toolbar ---

    private val autoHide = Runnable { hideToolbar() }

    private fun showToolbar() {
        if (inPip) return
        toolbar.visibility = View.VISIBLE
        handle.visibility = View.GONE
        handler.removeCallbacks(autoHide)
        handler.postDelayed(autoHide, 5000)
    }

    private fun hideToolbar() {
        handler.removeCallbacks(autoHide)
        toolbar.visibility = View.GONE
        val live = Session.state == Session.State.STREAMING || Session.state == Session.State.RECONNECTING
        handle.visibility = if (live && !inPip) View.VISIBLE else View.GONE
    }

    private fun setInputMode(m: Settings.InputMode) {
        inputMode = m
        settings.inputMode = m
        gestures.mode = if (m == Settings.InputMode.TRACKPAD) Gestures.Mode.TRACKPAD else Gestures.Mode.MOUSE
        updateModeButtons()
        updateStats()
    }

    private fun updateModeButtons() {
        gestures.mode = if (inputMode == Settings.InputMode.TRACKPAD) Gestures.Mode.TRACKPAD else Gestures.Mode.MOUSE
        for ((m, b) in modeButtons) b.background = rounded(if (m == inputMode) ACCENT else SURFACE_2, 10f)
    }

    private fun showSettings() {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(px(24f), px(12f), px(24f), 0)
        }
        box.addView(label("Touch on the PC's screen acts as", 13f))
        val modes = RadioGroup(this)
        val ids = mutableMapOf<Int, Settings.InputMode>()
        val descriptions = mapOf(
            Settings.InputMode.TOUCH to "Touch: like a touchscreen; the pen works in every mode",
            Settings.InputMode.MOUSE to "Mouse: tap to click, long-press for right-click, two fingers to scroll",
            Settings.InputMode.TRACKPAD to "Trackpad: slide to move the pointer, tap to click",
        )
        for (m in Settings.InputMode.entries) {
            val rb = RadioButton(this).apply {
                id = View.generateViewId()
                text = descriptions[m]
                isChecked = m == inputMode
            }
            ids[rb.id] = m
            modes.addView(rb)
        }
        box.addView(modes)
        box.addView(label("Picture quality and data use (applies from the next connection)", 13f), spaced(top = 12f))
        val qualities = RadioGroup(this)
        val qIds = mutableMapOf<Int, Settings.Quality>()
        for (q in Settings.Quality.entries) {
            val rb = RadioButton(this).apply {
                id = View.generateViewId()
                text = q.label
                isChecked = q == settings.quality
            }
            qIds[rb.id] = q
            qualities.addView(rb)
        }
        box.addView(qualities)
        box.addView(label("Trackpad speed", 13f), spaced(top = 12f))
        val speed = SeekBar(this).apply {
            max = 25
            progress = ((settings.trackpadSpeed - 0.5f) * 10).toInt().coerceIn(0, 25)
        }
        box.addView(speed)
        fun check(text: String, value: Boolean) = CheckBox(this).apply {
            this.text = text
            isChecked = value
            box.addView(this)
        }
        val pip = check("Shrink to a floating window when I leave the app", settings.autoPip)
        val statsBox = check("Show size and delay in the corner", settings.showStats)
        val reconnect = check("Reconnect by itself if the connection drops", settings.autoReconnect)
        val auto = check("Connect to the last PC when the app opens", settings.autoConnect)

        AlertDialog.Builder(this)
            .setTitle("Settings")
            .setView(ScrollView(this).apply { addView(box) })
            .setPositiveButton("Save") { _, _ ->
                ids[modes.checkedRadioButtonId]?.let { setInputMode(it) }
                qIds[qualities.checkedRadioButtonId]?.let { settings.quality = it }
                settings.trackpadSpeed = 0.5f + speed.progress / 10f
                gestures.speed = settings.trackpadSpeed
                settings.autoPip = pip.isChecked
                settings.showStats = statsBox.isChecked
                settings.autoReconnect = reconnect.isChecked
                settings.autoConnect = auto.isChecked
                refresh()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    // --- minimize and picture-in-picture ---

    private val pipSupported get() = packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)

    private fun pipParams(): PictureInPictureParams {
        val b = PictureInPictureParams.Builder()
        if (Session.videoWidth > 0 && Session.videoHeight > 0) {
            val r = Session.videoWidth.toFloat() / Session.videoHeight
            b.setAspectRatio(
                if (r in 0.42f..2.39f) Rational(Session.videoWidth, Session.videoHeight) else Rational(16, 9))
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            b.setAutoEnterEnabled(settings.autoPip && Session.state == Session.State.STREAMING)
            b.setSeamlessResizeEnabled(true)
        }
        return b.build()
    }

    private fun updatePip() {
        if (!pipSupported) return
        try { setPictureInPictureParams(pipParams()) } catch (ignored: Exception) {}
    }

    private fun minimize() {
        hideToolbar()
        if (keyboard.isShowing) keyboard.hide()
        val entered = pipSupported && try { enterPictureInPictureMode(pipParams()) } catch (e: Exception) { false }
        // Without picture-in-picture, go to the background; the connection stays up.
        if (!entered) moveTaskToBack(true)
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        // Android 12+ enters picture-in-picture by itself (setAutoEnterEnabled).
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S && pipSupported && settings.autoPip &&
            Session.state == Session.State.STREAMING) {
            try { enterPictureInPictureMode(pipParams()) } catch (ignored: Exception) {}
        }
    }

    override fun onPictureInPictureModeChanged(isInPictureInPictureMode: Boolean, newConfig: Configuration) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        inPip = isInPictureInPictureMode
        if (inPip) gestures.cancel()
        refresh()
    }

    // --- back, keys ---

    private fun onBack() {
        val live = Session.state == Session.State.STREAMING || Session.state == Session.State.RECONNECTING
        when {
            keyboard.isShowing -> keyboard.hide()
            live && toolbar.visibility == View.VISIBLE -> confirmDisconnect()
            live -> showToolbar()
            else -> finish()
        }
    }

    @Deprecated("Android 13+ uses the OnBackInvokedCallback registered in onCreate")
    override fun onBackPressed() = onBack()

    private fun confirmDisconnect() {
        AlertDialog.Builder(this)
            .setTitle("Disconnect from the PC?")
            .setPositiveButton("Disconnect") { _, _ -> hideToolbar(); Session.disconnect() }
            .setNeutralButton("Minimize") { _, _ -> minimize() }
            .setNegativeButton("Stay", null)
            .show()
    }

    /** A hardware keyboard on the tablet types on the PC. */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (Session.state == Session.State.STREAMING && !inPip && keyboard.forwardKey(event)) return true
        return super.dispatchKeyEvent(event)
    }

    // --- layout and input ---

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        root.post { layoutSurface() }
    }

    /** Letterbox the video so it keeps its aspect ratio. */
    private fun layoutSurface() {
        val vw = Session.videoWidth
        val vh = Session.videoHeight
        if (vw <= 0 || vh <= 0) return
        val rw = root.width.takeIf { it > 0 } ?: screenSize().first
        val rh = root.height.takeIf { it > 0 } ?: screenSize().second
        val scale = minOf(rw.toFloat() / vw, rh.toFloat() / vh)
        val lp = surfaceView.layoutParams as FrameLayout.LayoutParams
        val w = (vw * scale).toInt()
        val h = (vh * scale).toInt()
        if (lp.width == w && lp.height == h) return
        lp.width = w
        lp.height = h
        lp.gravity = Gravity.CENTER
        surfaceView.layoutParams = lp
        gestures.setSize(w, h)
    }

    private fun onSurfaceTouch(v: View, e: MotionEvent): Boolean {
        val c = Session.client ?: return false
        if (Session.state != Session.State.STREAMING || inPip) return true
        if (toolbar.visibility == View.VISIBLE) hideToolbar()
        // The pen always acts as a pen; fingers follow the chosen mode.
        val pen = (0 until e.pointerCount).any { isPen(e, it) }
        if (inputMode == Settings.InputMode.TOUCH || pen) {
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
        gestures.setSize(v.width, v.height)
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val i = e.actionIndex
                gestures.down(e.getPointerId(i), e.getX(i), e.getY(i), e.eventTime)
            }
            MotionEvent.ACTION_MOVE -> {
                val pts = HashMap<Int, FloatArray>()
                for (i in 0 until e.pointerCount) pts[e.getPointerId(i)] = floatArrayOf(e.getX(i), e.getY(i))
                gestures.move(pts)
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP ->
                gestures.up(e.getPointerId(e.actionIndex), e.eventTime)
            MotionEvent.ACTION_CANCEL -> gestures.cancel()
        }
        return true
    }

    /** Pen hovering above the screen (S Pen and other active styluses). */
    private fun onSurfaceHover(v: View, e: MotionEvent): Boolean {
        val c = Session.client ?: return false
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

    /** Sends gesture output to the PC. */
    private object MouseOut : MouseSink {
        override fun moveTo(x: Float, y: Float) {
            Session.client?.sendMouse(Protocol.MOUSE_MOVE_ABSOLUTE, 0, x, y, 0f)
        }
        override fun moveBy(dx: Float, dy: Float) {
            Session.client?.sendMouse(Protocol.MOUSE_MOVE_RELATIVE, 0, dx, dy, 0f)
        }
        override fun button(button: Int, down: Boolean) {
            Session.client?.sendMouse(
                if (down) Protocol.MOUSE_BUTTON_DOWN else Protocol.MOUSE_BUTTON_UP, button, 0f, 0f, 0f)
        }
        override fun wheel(vertical: Float, horizontal: Float) {
            val c = Session.client ?: return
            if (vertical != 0f) c.sendMouse(Protocol.MOUSE_WHEEL, 0, 0f, 0f, vertical)
            if (horizontal != 0f) c.sendMouse(Protocol.MOUSE_HWHEEL, 0, 0f, 0f, horizontal)
        }
    }

    private class HandlerScheduler(private val h: Handler) : Scheduler {
        override fun post(delayMs: Long, r: Runnable) { h.postDelayed(r, delayMs) }
        override fun cancel(r: Runnable) { h.removeCallbacks(r) }
    }

    companion object {
        private val BACKGROUND = Color.rgb(11, 15, 25)
        private val SURFACE_2 = Color.rgb(55, 65, 81)
        private val ACCENT = Color.rgb(37, 99, 235)
        private val DANGER = Color.rgb(185, 28, 28)
        private val TEXT_DIM = Color.rgb(156, 163, 175)
    }
}
