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
class MainActivity : Activity(), Session.Ui, Transfers.Ui {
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
    private lateinit var unlockBar: LinearLayout
    private lateinit var transferBar: LinearLayout
    private lateinit var transferTitle: TextView
    private lateinit var transferDetail: TextView
    private lateinit var transferProgress: android.widget.ProgressBar
    private var readyLine: TextView? = null
    private lateinit var menu: QuickMenu
    private lateinit var drawLayer: DrawingLayer
    private lateinit var drawBar: LinearLayout
    private lateinit var writePanel: LinearLayout
    private lateinit var writeField: EditText
    private var drawing = false
    /** View-only: touches and the pen don't reach the PC. */
    private var locked = false

    // Pinch zoom of the picture (trackpad mode): the video and the drawing
    // layer are scaled by [zoomScale] from their top-left corner and moved by
    // ([zoomTx], [zoomTy]) view pixels. Touches still land on the right spot,
    // because Android maps them back through the views' transform.
    private var zoomScale = 1f
    private var zoomTx = 0f
    private var zoomTy = 0f

    private fun applyZoom() {
        val w = surfaceView.width.toFloat()
        val h = surfaceView.height.toFloat()
        zoomScale = zoomScale.coerceIn(1f, MAX_ZOOM)
        if (zoomScale < 1.02f) zoomScale = 1f
        zoomTx = zoomTx.coerceIn(minOf(0f, w - w * zoomScale), 0f)
        zoomTy = zoomTy.coerceIn(minOf(0f, h - h * zoomScale), 0f)
        for (v in listOf<View>(surfaceView, drawLayer)) {
            v.pivotX = 0f; v.pivotY = 0f
            v.scaleX = zoomScale; v.scaleY = zoomScale
            v.translationX = zoomTx; v.translationY = zoomTy
        }
    }

    private fun resetZoom() {
        zoomScale = 1f; zoomTx = 0f; zoomTy = 0f
        if (::drawLayer.isInitialized) applyZoom()
    }
    private var penWasPressed = false

    // Presentation mode.
    private lateinit var presentBar: android.widget.HorizontalScrollView
    private lateinit var timerText: TextView
    private val toolButtons = HashMap<Presenter.PenTool, Button>()
    private var presenting = false
    private var penTool = Presenter.PenTool.LASER
    private var presentStart = 0L
    private var penPressing = false
    private var inkColor = Presenter.INK_COLORS[0]
    private var inking = false
    private lateinit var colorButton: Button
    private var swipeX = 0f
    private var swipeY = 0f
    private var swipeTime = 0L
    private var swipeFingers = 0
    private val tick = object : Runnable {
        override fun run() {
            timerText.text = if (presentStart == 0L) "0:00" else
                Presenter.clock(android.os.SystemClock.elapsedRealtime() - presentStart)
            if (presenting) handler.postDelayed(this, 1000)
        }
    }

    private lateinit var panelScroll: ScrollView
    private lateinit var lastPcBox: LinearLayout
    private lateinit var pcList: LinearLayout
    private lateinit var hostField: EditText
    private lateinit var status: TextView
    private lateinit var cancelButton: Button

    private lateinit var gestures: Gestures
    private var inputMode = Settings.InputMode.TRACKPAD
    private var inPip = false
    private var lastRtt = -1L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Session.init(this)
        settings = Settings(this)
        inputMode = settings.inputMode
        applyOrientation()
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
        gestures = Gestures(MouseOut(), HandlerScheduler(handler), dp)
        gestures.speed = settings.trackpadSpeed
        gestures.mode = Gestures.Mode.TRACKPAD
        buildUi()
        setContentView(root)
        // Re-fit the video whenever the available area changes (bars, rotation, picture-in-picture).
        root.addOnLayoutChangeListener { _, l, t, r, b, ol, ot, or_, ob ->
            if (r - l != or_ - ol || b - t != ob - ot) root.post { layoutSurface(); menu.relayout() }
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
            connectLast(last)
        }
        if (Session.state == Session.State.IDLE) scan()
    }

    private val clipListener = android.content.ClipboardManager.OnPrimaryClipChangedListener {
        Session.clipboardToPc()
    }

    override fun onStart() {
        super.onStart()
        Session.ui = this
        Transfers.ui = this
        started = true
        (getSystemService(CLIPBOARD_SERVICE) as android.content.ClipboardManager).addPrimaryClipChangedListener(clipListener)
        refresh()
    }

    override fun onStop() {
        (getSystemService(CLIPBOARD_SERVICE) as android.content.ClipboardManager).removePrimaryClipChangedListener(clipListener)
        if (Session.ui === this) Session.ui = null
        if (Transfers.ui === this) Transfers.ui = null
        started = false
        Transfers.setListening(false)
        super.onStop()
    }

    /** Android lets apps read the clipboard only while focused: catch up on what was copied elsewhere. */
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus && Session.state == Session.State.STREAMING) root.post { Session.clipboardToPc() }
    }

    private var started = false

    /** Files are moving, or the PC became ready to send some. */
    override fun onTransfers() {
        val p = Transfers.progress
        transferBar.visibility = if (p != null && !inPip) View.VISIBLE else View.GONE
        if (p != null) {
            transferTitle.text = p.title
            transferDetail.text = p.detail
            transferProgress.isIndeterminate = p.fraction < 0
            if (p.fraction >= 0) transferProgress.progress = (p.fraction * 1000).toInt()
        }
        readyLine?.text = Transfers.readyFor?.let { "Ready for files from $it" }
            ?: "Files from the PC arrive while this screen is open and the PC is on the same network."
    }

    private fun pickFiles() {
        val intent = android.content.Intent(android.content.Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(android.content.Intent.CATEGORY_OPENABLE)
            type = "*/*"
            putExtra(android.content.Intent.EXTRA_ALLOW_MULTIPLE, true)
        }
        try {
            @Suppress("DEPRECATION")
            startActivityForResult(intent, PICK_FILES)
        } catch (e: Exception) {
            Session.toast("No file picker available")
        }
    }

    @Deprecated("Framework Activity API")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: android.content.Intent?) {
        @Suppress("DEPRECATION")
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != PICK_FILES || resultCode != RESULT_OK || data == null) return
        val uris = mutableListOf<android.net.Uri>()
        data.clipData?.let { clip -> for (i in 0 until clip.itemCount) uris += clip.getItemAt(i).uri }
        if (uris.isEmpty()) data.data?.let { uris += it }
        if (uris.isEmpty()) return
        val c = Session.client
        if (c == null || Session.state != Session.State.STREAMING || Session.fileEndpoint() != null) {
            Transfers.send(this, uris)
        } else {
            // Over the internet there is only the screen connection.
            for (u in uris) c.sendFile(u)
            Session.toast(if (uris.size == 1) "Sending 1 file to the PC (Downloads\\AndroScreen)"
                else "Sending ${uris.size} files to the PC (Downloads\\AndroScreen)")
        }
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
                // The PC sends about 30 frames a second. Saying so keeps phones
                // with variable refresh (90/120 Hz) from switching the panel's
                // rate back and forth, which can show as flicker.
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    try {
                        holder.surface.setFrameRate(30f, android.view.Surface.FRAME_RATE_COMPATIBILITY_DEFAULT)
                    } catch (ignored: Exception) {}
                }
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
        buildDrawing()
        buildWritePanel()
        buildPresentBar()
        menu = QuickMenu(this, root, getSharedPreferences("androscreen", MODE_PRIVATE))
        menu.setSections(menuSections())
        buildPanel()
        // Last, so it is on top of the connect screen too.
        root.addView(transferBar, FrameLayout.LayoutParams(
            px(400f).coerceAtMost(resources.displayMetrics.widthPixels - px(32f)), ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply { bottomMargin = px(24f) })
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

        // The PC is locked: show its lock screen here and type the PIN.
        unlockBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = rounded(Color.argb(230, 31, 41, 55), 14f)
            setPadding(px(16f), px(8f), px(8f), px(8f))
            visibility = View.GONE
        }
        unlockBar.addView(label("The PC is locked", 14f, Color.WHITE))
        unlockBar.addView(button("Unlock") {
            Session.client?.requestUnlock()
            // Out of the way while the lock screen shows; the PC offers it
            // again if this unlock attempt ends with the PC still locked.
            Session.canUnlock = false
            refresh()
            if (!keyboard.isShowing) keyboard.toggle()
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, px(40f)).apply { marginStart = px(12f) })
        // Files on their way, over the connect screen or the PC's picture.
        transferBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = rounded(Color.argb(235, 31, 41, 55), 14f)
            setPadding(px(16f), px(10f), px(10f), px(10f))
            visibility = View.GONE
            elevation = 6 * dp
        }
        transferTitle = label("", 14f, Color.WHITE).apply {
            isSingleLine = true
            ellipsize = android.text.TextUtils.TruncateAt.MIDDLE
        }
        transferDetail = label("", 12f)
        transferProgress = android.widget.ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 1000
            progressTintList = android.content.res.ColorStateList.valueOf(ACCENT)
            indeterminateTintList = android.content.res.ColorStateList.valueOf(ACCENT)
        }
        transferBar.addView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(transferTitle)
            addView(transferProgress, spaced(top = 2f))
            addView(transferDetail)
        }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        transferBar.addView(button("Cancel") { Transfers.cancel() }, LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, px(40f)).apply { marginStart = px(12f) })

        root.addView(unlockBar, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.TOP or Gravity.CENTER_HORIZONTAL).apply { topMargin = px(16f) })
    }

    private fun menuSections(): List<QuickMenu.Section> {
        fun shortcut(label: String, mods: Int, key: Int) =
            QuickMenu.Item(label) { Session.client?.sendShortcut(mods, key) }
        val ctrl = Protocol.MOD_CTRL
        // Tools for the app in front on the PC come first.
        val ctx = Session.appContext
        val forApp = if (ctx != null && settings.adaptToApp) {
            AppTools.forContext(ctx).map { t -> QuickMenu.Item(t.label) { runTool(t.action) } }
        } else emptyList()
        val appSection = if (forApp.isEmpty()) emptyList() else listOf(QuickMenu.Section(ctx!!.name, forApp))
        return appSection + listOf(
            QuickMenu.Section("Input", listOf(
                QuickMenu.Item("Trackpad", { inputMode == Settings.InputMode.TRACKPAD }) {
                    setInputMode(Settings.InputMode.TRACKPAD)
                },
                QuickMenu.Item("Touch", { inputMode == Settings.InputMode.TOUCH }) {
                    setInputMode(Settings.InputMode.TOUCH)
                },
                QuickMenu.Item("Keyboard", { keyboard.isShowing }) { menu.close(); keyboard.toggle() },
                QuickMenu.Item("Draw", { drawing }) { menu.close(); setDrawing(!drawing) },
                QuickMenu.Item("Write", { writePanel.visibility == View.VISIBLE }) { menu.close(); toggleWrite() },
                QuickMenu.Item("Present", { presenting }) { menu.close(); setPresenting(!presenting) },
                QuickMenu.Item("Reset zoom", { zoomScale > 1f }) { resetZoom() },
                QuickMenu.Item("Lock touch", { locked }) {
                    locked = !locked
                    gestures.cancel()
                    updateStats()
                },
            )),
            QuickMenu.Section("Shortcuts", listOf(
                shortcut("Copy", ctrl, 'C'.code),
                shortcut("Paste", ctrl, 'V'.code),
                shortcut("Cut", ctrl, 'X'.code),
                shortcut("Undo", ctrl, 'Z'.code),
                shortcut("Redo", ctrl, 'Y'.code),
                shortcut("Select all", ctrl, 'A'.code),
                shortcut("Save", ctrl, 'S'.code),
                shortcut("Find", ctrl, 'F'.code),
                shortcut("Escape", 0, Protocol.KEY_ESCAPE),
                shortcut("Start", Protocol.MOD_WIN, 0),
                shortcut("Switch app", Protocol.MOD_ALT, Protocol.KEY_TAB),
                shortcut("Task View", Protocol.MOD_WIN, Protocol.KEY_TAB),
                shortcut("Desktop", Protocol.MOD_WIN, 'D'.code),
                shortcut("Snip", Protocol.MOD_WIN or Protocol.MOD_SHIFT, 'S'.code),
                shortcut("Task Manager", ctrl or Protocol.MOD_SHIFT, Protocol.KEY_ESCAPE),
                shortcut("Close window", Protocol.MOD_ALT, Protocol.KEY_F1 + 3),
            )),
            QuickMenu.Section("Media", listOf(
                QuickMenu.Item("Vol −") { Session.mediaKey(Protocol.KEY_VOLUME_DOWN) },
                QuickMenu.Item("Mute") { Session.mediaKey(Protocol.KEY_VOLUME_MUTE) },
                QuickMenu.Item("Vol +") { Session.mediaKey(Protocol.KEY_VOLUME_UP) },
                QuickMenu.Item("⏮") { Session.mediaKey(Protocol.KEY_PREV_TRACK) },
                QuickMenu.Item("Play / pause") { Session.mediaKey(Protocol.KEY_PLAY_PAUSE) },
                QuickMenu.Item("⏭") { Session.mediaKey(Protocol.KEY_NEXT_TRACK) },
                QuickMenu.Item("Volume buttons → PC", { Session.volumeKeysToPc }) {
                    Session.setVolumeKeysToPc(!Session.volumeKeysToPc)
                },
            )),
            QuickMenu.Section("Share", listOf(
                QuickMenu.Item("Send clipboard") { Session.clipboardToPc(force = true) },
                QuickMenu.Item("Screenshot") {
                    menu.close()
                    Session.client?.requestScreenshot()
                },
                QuickMenu.Item("Send files") { menu.close(); pickFiles() },
                QuickMenu.Item("Camera to PC", { Session.cameraOn }) {
                    if (Session.cameraOn) Session.stopCamera() else withPermission(Manifest.permission.CAMERA) { Session.startCamera() }
                },
                QuickMenu.Item("Mic to PC", { Session.micOn }) {
                    if (Session.micOn) Session.stopMic() else withPermission(Manifest.permission.RECORD_AUDIO) { Session.startMic() }
                },
                QuickMenu.Item("PC sound", { Session.pcSoundOn }) {
                    Session.setPcSound(!Session.pcSoundOn)
                },
                QuickMenu.Item("Sound only here", { Session.mutePcSpeakers }) {
                    Session.setMutePcSpeakers(!Session.mutePcSpeakers)
                },
                QuickMenu.Item("Privacy mode", { Session.privacyOn }) {
                    Session.setPrivacy(!Session.privacyOn)
                },
                QuickMenu.Item("Record", { Session.recording }) {
                    Session.toggleRecording()
                },
            ) + (if (Session.cameraOn) listOf(
                QuickMenu.Item(if (Session.cameraFront) "Use back camera" else "Use front camera") {
                    Session.startCamera(!Session.cameraFront)
                }) else emptyList()) + listOf(
            ) + (if (Session.displays.size > 1) listOf(
                QuickMenu.Item("Switch screen") { menu.close(); chooseDisplay() }) else emptyList())),
            QuickMenu.Section("Screen", Settings.Orientation.values().map { o ->
                QuickMenu.Item(o.label, { settings.orientation == o }) { setOrientation(o) }
            }),
            QuickMenu.Section("Session", listOf(
                QuickMenu.Item("Minimize") { menu.close(); minimize() },
                QuickMenu.Item("Settings") { menu.close(); showSettings() },
                QuickMenu.Item("Disconnect") { menu.close(); confirmDisconnect() },
            )),
        )
    }

    private var afterPermission: (() -> Unit)? = null

    /** Runs [then] once [permission] is granted, asking first if needed. */
    private fun withPermission(permission: String, then: () -> Unit) {
        if (checkSelfPermission(permission) == android.content.pm.PackageManager.PERMISSION_GRANTED) {
            then()
        } else {
            afterPermission = then
            requestPermissions(arrayOf(permission), CAPTURE_PERMISSION)
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != CAPTURE_PERMISSION) return
        val then = afterPermission
        afterPermission = null
        if (grantResults.isNotEmpty() && grantResults[0] == android.content.pm.PackageManager.PERMISSION_GRANTED) {
            then?.invoke()
        } else {
            Session.toast("AndroScreen needs that permission to share it with the PC. You can allow it in Android Settings > Apps.")
        }
    }

    private fun runTool(a: AppTools.Action) {
        val c = Session.client ?: return
        when (a) {
            is AppTools.Action.Shortcut -> c.sendShortcut(a.mods, a.key)
            is AppTools.Action.Zoom -> {
                c.sendCombo(Protocol.COMBO_DOWN, Protocol.MOD_CTRL, 0)
                c.sendMouse(Protocol.MOUSE_WHEEL, 0, 0f, 0f, a.direction.toFloat())
                c.sendCombo(Protocol.COMBO_UP, Protocol.MOD_CTRL, 0)
            }
            AppTools.Action.Present -> { menu.close(); if (!presenting) setPresenting(true) }
            AppTools.Action.Draw -> { menu.close(); if (!drawing) setDrawing(true) }
        }
    }

    /** True if the presenter bar opened by itself for a slide show. */
    private var autoPresented = false

    override fun onAppContext(previous: AppTools.Context?, now: AppTools.Context) {
        menu.setSections(menuSections())
        if (!settings.adaptToApp) return
        val wasShow = previous?.slideshow == true
        if (now.slideshow && !wasShow && !presenting) {
            setPresenting(true)
            autoPresented = true
            if (presentStart == 0L) { presentStart = android.os.SystemClock.elapsedRealtime(); tick.run() }
            // Match PowerPoint's pointer to the tool picked here.
            handler.postDelayed({ if (presenting) setPenTool(penTool) }, 800)
            Session.toast("Slide show started: presenter controls are open")
        } else if (wasShow && !now.slideshow && now.exe == previous?.exe && autoPresented && presenting) {
            // The show ended (back in PowerPoint's editor).
            autoPresented = false
            setPresenting(false)
        }
    }

    private fun buildDrawing() {
        drawLayer = DrawingLayer(this).apply { visibility = View.GONE }
        root.addView(drawLayer, FrameLayout.LayoutParams(0, 0, Gravity.CENTER))
        drawBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = rounded(Color.argb(235, 17, 24, 39), 16f)
            setPadding(px(8f), px(8f), px(8f), px(8f))
            visibility = View.GONE
        }
        val colors = listOf(Color.rgb(239, 68, 68), Color.rgb(250, 204, 21), Color.rgb(34, 197, 94),
            Color.rgb(59, 130, 246), Color.WHITE, Color.BLACK)
        val swatches = mutableListOf<View>()
        fun mark() = swatches.forEachIndexed { i, v ->
            v.background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(colors[i])
                setStroke(px(if (colors[i] == drawLayer.color) 3f else 1f), Color.WHITE)
            }
        }
        for (c in colors) {
            val v = View(this)
            v.setOnClickListener { drawLayer.color = c; mark() }
            swatches += v
            drawBar.addView(v, LinearLayout.LayoutParams(px(32f), px(32f)).apply { marginEnd = px(8f) })
        }
        mark()
        fun add(label: String, color: Int = SURFACE_2, f: () -> Unit) = drawBar.addView(button(label, color, f),
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, px(40f)).apply { marginStart = px(4f) })
        add("Undo") { drawLayer.undo() }
        add("Clear") { drawLayer.clear() }
        add("Save to PC", ACCENT) { saveDrawing() }
        add("Done") { setDrawing(false) }
        root.addView(drawBar, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply { bottomMargin = px(16f) })
    }

    private fun setDrawing(on: Boolean) {
        drawing = on
        if (on) gestures.cancel()
        drawLayer.visibility = if (on) View.VISIBLE else View.GONE
        drawBar.visibility = if (on && !inPip) View.VISIBLE else View.GONE
        if (!on) drawLayer.clear()
        menu.refresh()
        updateStats()
    }

    /** Combines the PC's picture with the drawing and sends it to the PC as a PNG. */
    private fun saveDrawing() {
        val c = Session.client ?: return
        val w = surfaceView.width
        val h = surfaceView.height
        if (w <= 0 || h <= 0) return
        val bmp = android.graphics.Bitmap.createBitmap(w, h, android.graphics.Bitmap.Config.ARGB_8888)
        android.view.PixelCopy.request(surfaceView, bmp, { result ->
            if (result != android.view.PixelCopy.SUCCESS) {
                Session.toast("Could not capture the picture")
                return@request
            }
            drawLayer.drawOnto(bmp)
            Thread {
                try {
                    val f = java.io.File(cacheDir, "drawing.png")
                    java.io.FileOutputStream(f).use { bmp.compress(android.graphics.Bitmap.CompressFormat.PNG, 100, it) }
                    val stamp = java.text.SimpleDateFormat("yyyy-MM-dd HHmmss", java.util.Locale.US).format(java.util.Date())
                    c.sendFile(android.net.Uri.fromFile(f), "Drawing $stamp.png")
                } catch (e: Exception) {
                    runOnUiThread { Session.toast("Could not save the drawing: ${e.message}") }
                }
            }.start()
        }, handler)
    }

    private fun buildPresentBar() {
        val bar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = rounded(Color.argb(235, 17, 24, 39), 16f)
            setPadding(px(8f), px(8f), px(8f), px(8f))
        }
        fun add(label: String, color: Int = SURFACE_2, wide: Boolean = false, f: () -> Unit) =
            button(label, color, f).also {
                if (wide) { it.textSize = 18f; it.minWidth = px(120f) }
                bar.addView(it, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                    px(if (wide) 56f else 44f)).apply { marginStart = px(4f); marginEnd = px(4f) })
            }
        add("◀  Back", ACCENT, wide = true) { slide(Presenter.Action.BACK) }
        add("Start") { startShow(fromHere = false) }
        add("From here") { startShow(fromHere = true) }
        add("Black") { Session.client?.sendShortcut(0, 'B'.code) }
        for (t in Presenter.PenTool.entries) toolButtons[t] = add(t.label) { setPenTool(t) }
        colorButton = add("Colour") {
            val i = Presenter.INK_COLORS.indexOf(inkColor)
            inkColor = Presenter.INK_COLORS[(i + 1) % Presenter.INK_COLORS.size]
            markTool()
        }
        add("Undo ink") { Session.client?.sendInk(Protocol.INK_UNDO) }
        add("Erase ink") {
            Session.client?.sendShortcut(0, 'E'.code)
            Session.client?.sendInk(Protocol.INK_CLEAR)
        }
        timerText = label("0:00", 18f, Color.WHITE).apply {
            setPadding(px(12f), 0, px(12f), 0)
            setOnClickListener { presentStart = android.os.SystemClock.elapsedRealtime(); tick.run() }
        }
        bar.addView(timerText)
        add("End show", DANGER) { Session.client?.sendShortcut(0, Protocol.KEY_ESCAPE); presentStart = 0L; tick.run() }
        add("Close") { setPresenting(false) }
        add("Next  ▶", ACCENT, wide = true) { slide(Presenter.Action.NEXT) }
        presentBar = android.widget.HorizontalScrollView(this).apply {
            visibility = View.GONE
            isHorizontalScrollBarEnabled = false
            addView(bar)
        }
        root.addView(presentBar, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply { bottomMargin = px(12f) })
        markTool()
    }

    private fun setPresenting(on: Boolean) {
        presenting = on
        if (!on) autoPresented = false
        gestures.cancel()
        if (on) {
            if (drawing) setDrawing(false)
            if (writePanel.visibility == View.VISIBLE) toggleWrite()
            handler.removeCallbacks(tick)
            tick.run()
        } else {
            releasePen()
            handler.removeCallbacks(tick)
            // Ink over the PC's screen goes away with the presenter bar.
            Session.client?.sendInk(Protocol.INK_CLEAR)
        }
        presentBar.visibility = if (on && !inPip) View.VISIBLE else View.GONE
        menu.refresh()
        updateStats()
    }

    private fun slide(a: Presenter.Action) {
        val c = Session.client ?: return
        when (a) {
            Presenter.Action.NEXT -> c.sendShortcut(0, Protocol.KEY_RIGHT)
            Presenter.Action.BACK -> c.sendShortcut(0, Protocol.KEY_LEFT)
            Presenter.Action.NONE -> return
        }
        surfaceView.performHapticFeedback(android.view.HapticFeedbackConstants.CONTEXT_CLICK)
    }

    /** F5 starts PowerPoint's slide show from the beginning, Shift+F5 from the current slide. */
    private fun startShow(fromHere: Boolean) {
        val c = Session.client ?: return
        c.sendShortcut(if (fromHere) Protocol.MOD_SHIFT else 0, Protocol.KEY_F1 + 4)
        presentStart = android.os.SystemClock.elapsedRealtime()
        tick.run()
        // Pick the pen tool once the show has opened.
        handler.postDelayed({ if (presenting) setPenTool(penTool) }, 1500)
    }

    private fun setPenTool(t: Presenter.PenTool) {
        releasePen()
        penTool = t
        val (mods, key) = Presenter.toolShortcut(t)
        Session.client?.sendShortcut(mods, key)
        markTool()
    }

    private fun markTool() {
        toolButtons.forEach { (t, b) ->
            b.background = rounded(if (t == penTool) ACCENT else SURFACE_2, 10f)
        }
        if (::colorButton.isInitialized) {
            colorButton.background = rounded(SURFACE_2, 10f).apply { setStroke(px(4f), inkColor) }
        }
    }

    private fun releasePen() {
        if (inking) {
            Session.client?.sendInk(Protocol.INK_END)
            inking = false
        }
        if (penPressing) {
            Session.client?.sendMouse(Protocol.MOUSE_BUTTON_UP, Protocol.MOUSE_LEFT, 0f, 0f, 0f)
            penPressing = false
        }
    }

    /**
     * While presenting, the pen moves the PC pointer to where it is (hovering
     * or touching), so the laser follows it, and touching draws with the ink
     * tools. A finger swipe or tap changes slides.
     */
    private fun onPresentTouch(c: StreamClient, v: View, e: MotionEvent) {
        val pen = (0 until e.pointerCount).any { isPen(e, it) }
        if (pen) {
            swipeFingers = 0
            val i = (0 until e.pointerCount).first { isPen(e, it) }
            val x = (e.getX(i) / v.width).coerceIn(0f, 1f)
            val y = (e.getY(i) / v.height).coerceIn(0f, 1f)
            if (penTool == Presenter.PenTool.DRAW) {
                when (e.actionMasked) {
                    MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                        // About 3 dp on the tablet, a little heavier with pressure.
                        val w = (2f + 3f * e.getPressure(i).coerceIn(0f, 1f)) * dp / v.width
                        c.sendInk(Protocol.INK_BEGIN, inkColor, w, x, y)
                        inking = true
                    }
                    MotionEvent.ACTION_MOVE -> if (inking) {
                        for (h in 0 until e.historySize) {
                            c.sendInk(Protocol.INK_POINT, x = (e.getHistoricalX(i, h) / v.width).coerceIn(0f, 1f),
                                y = (e.getHistoricalY(i, h) / v.height).coerceIn(0f, 1f))
                        }
                        c.sendInk(Protocol.INK_POINT, x = x, y = y)
                    }
                    MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_CANCEL -> releasePen()
                }
                return
            }
            c.sendMouse(Protocol.MOUSE_MOVE_ABSOLUTE, 0, x, y, 0f)
            when (e.actionMasked) {
                MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> if (Presenter.penPresses(penTool) && !penPressing) {
                    c.sendMouse(Protocol.MOUSE_BUTTON_DOWN, Protocol.MOUSE_LEFT, 0f, 0f, 0f)
                    penPressing = true
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_CANCEL -> releasePen()
            }
            return
        }
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                swipeX = e.x; swipeY = e.y; swipeTime = e.eventTime; swipeFingers = 1
            }
            MotionEvent.ACTION_POINTER_DOWN -> swipeFingers = 2
            MotionEvent.ACTION_UP -> {
                if (swipeFingers == 1) {
                    slide(Presenter.classify((e.x - swipeX) / dp, (e.y - swipeY) / dp, e.eventTime - swipeTime))
                }
                swipeFingers = 0
            }
            MotionEvent.ACTION_CANCEL -> swipeFingers = 0
        }
    }

    private fun buildWritePanel() {
        writePanel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = rounded(Color.argb(240, 17, 24, 39), 16f)
            setPadding(px(12f), px(12f), px(12f), px(12f))
            visibility = View.GONE
        }
        writePanel.addView(label("Write with the S Pen (or type). Your handwriting turns into text here; then send it.", 13f))
        writeField = EditText(this).apply {
            hint = "Write here"
            setTextColor(Color.WHITE)
            setHintTextColor(Color.GRAY)
            textSize = 20f
            gravity = Gravity.TOP or Gravity.START
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
            background = rounded(Color.rgb(31, 41, 55), 10f)
            setPadding(px(12f), px(10f), px(12f), px(10f))
        }
        writePanel.addView(writeField, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, px(140f)).apply {
            topMargin = px(8f)
        })
        val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.END }
        fun add(label: String, color: Int = SURFACE_2, f: () -> Unit) = row.addView(button(label, color, f),
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, px(42f)).apply { marginStart = px(8f) })
        add("Close") { toggleWrite() }
        add("Clear") { writeField.setText("") }
        add("Enter") { Session.client?.sendKey(Protocol.KEY_ENTER) }
        add("Type on PC", ACCENT) {
            val t = writeField.text.toString()
            if (t.isNotEmpty()) {
                Session.client?.sendText(t)
                writeField.setText("")
            }
        }
        writePanel.addView(row, spaced(top = 8f))
        root.addView(writePanel, FrameLayout.LayoutParams(px(560f).coerceAtMost(resources.displayMetrics.widthPixels),
            ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply { bottomMargin = px(16f) })
    }

    private fun toggleWrite() {
        val show = writePanel.visibility != View.VISIBLE
        writePanel.visibility = if (show) View.VISIBLE else View.GONE
        if (show) writeField.requestFocus() else {
            (getSystemService(INPUT_METHOD_SERVICE) as android.view.inputmethod.InputMethodManager)
                .hideSoftInputFromWindow(writeField.windowToken, 0)
        }
        menu.refresh()
    }

    private fun chooseDisplay() {
        val names = Session.displays
        if (names.size < 2) return
        AlertDialog.Builder(this)
            .setTitle("Show which PC screen?")
            .setSingleChoiceItems(names.toTypedArray(), Session.currentDisplay) { d, i ->
                Session.selectDisplay(i)
                d.dismiss()
            }
            .setNegativeButton("Cancel", null)
            .show()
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
        val searchRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        searchRow.addView(button("Search again") { scan() })
        searchRow.addView(button("Scan QR code", ACCENT) { scanQr() },
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                marginStart = px(8f)
            })
        panel.addView(searchRow, spaced(ViewGroup.LayoutParams.WRAP_CONTENT))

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
            // An internet address of the paired PC: if it doesn't answer
            // directly, fall back to hole punching like "Connect to <PC>".
            val last = settings.lastPc
            val fp = last?.fingerprint
            if (!Networks.isLocalAddress(h) && fp != null && paired.get(fp) != null) {
                reachAndConnect(last.name, emptyList(), listOf(QrLink.Endpoint(h, p)), fp)
            } else {
                connect(h, p)
            }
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
        readyLine = null
        val last = settings.lastPc ?: return
        lastPcBox.addView(label("Last used", 13f).apply { typeface = Typeface.DEFAULT_BOLD })
        lastPcBox.addView(button("Connect to ${last.name}", ACCENT) { connectLast(last) },
            spaced(top = 4f))
        if (last.fingerprint?.let { paired.get(it) } != null) {
            lastPcBox.addView(button("Send files to ${last.name}") { askForNotifications(); pickFiles() }, spaced(top = 4f))
            readyLine = label("", 12f)
            lastPcBox.addView(readyLine, spaced(top = 4f))
        }
        val macs = last.fingerprint?.let { settings.wakeMacs(it) }.orEmpty()
        if (macs.isNotEmpty()) {
            lastPcBox.addView(button("Wake ${last.name}") {
                Thread {
                    val n = Wake.send(applicationContext, macs)
                    runOnUiThread {
                        Session.toast(if (n > 0) "Wake-up sent to ${last.name}. Give it a few seconds, then connect."
                            else "Couldn't send the wake-up. Is the tablet on the PC's network?")
                    }
                }.start()
            }, spaced(top = 4f))
        }
    }

    // --- state ---

    /** Shows whatever [Session] is doing now. */
    private fun refresh() {
        val s = Session.state
        val live = s == Session.State.STREAMING || s == Session.State.RECONNECTING
        panelScroll.visibility = if (live) View.GONE else View.VISIBLE
        surfaceView.visibility = if (live) View.VISIBLE else View.GONE
        menu.visible = live && !inPip
        menu.setSections(menuSections())
        if (!live && drawing) setDrawing(false)
        if (!live && presenting) setPresenting(false)
        presentBar.visibility = if (presenting && live && !inPip) View.VISIBLE else View.GONE
        drawBar.visibility = if (drawing && live && !inPip) View.VISIBLE else View.GONE
        if ((!live || inPip) && writePanel.visibility == View.VISIBLE) toggleWrite()
        stats.visibility = if (live && !inPip && settings.showStats) View.VISIBLE else View.GONE
        banner.visibility = if (s == Session.State.RECONNECTING && !inPip) View.VISIBLE else View.GONE
        unlockBar.visibility = if (live && !inPip && s == Session.State.STREAMING &&
            Session.pcLocked && Session.canUnlock) View.VISIBLE else View.GONE
        bannerText.text = "${Session.message}. Reconnecting" +
            (if (Session.retryIn > 0) " in ${Session.retryIn} s…" else "…")
        status.text = when (s) {
            Session.State.CONNECTING -> Session.message
            Session.State.IDLE -> Session.message
            else -> ""
        }
        status.setTextColor(if (s == Session.State.CONNECTING) TEXT_DIM else Color.rgb(252, 165, 165))
        cancelButton.visibility = if (s == Session.State.CONNECTING) View.VISIBLE else View.GONE
        if (live && !wasLive) {
            // A reconnect may have greeted the PC with an older size.
            sentSize = null
            root.post { reportScreenSize() }
        }
        wasLive = live
        if (live) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            enterImmersive()
            layoutSurface()
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            if (keyboard.isShowing) keyboard.hide()
            refreshLastPc()
        }
        updateStats()
        updatePip()
        // While the connect screen shows, the PC can send files here.
        Transfers.setListening(started && s == Session.State.IDLE)
        onTransfers()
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
        parts += when {
            drawing -> "Drawing"
            locked -> "Touch locked"
            else -> inputMode.label
        }
        stats.text = parts.joinToString("  ·  ")
    }

    private fun connect(host: String, port: Int, fingerprint: String? = null) {
        if (Session.client != null) return
        askForNotifications()
        val size = screenSize()
        val q = settings.quality
        val info = Protocol.HelloInfo(
            "${Build.MANUFACTURER} ${Build.MODEL}", size.first, size.second, resources.displayMetrics.densityDpi,
            q.maxKbps, q.maxFps)
        lastRtt = -1
        sentSize = size
        Session.connect(host, port, info, fingerprint)
    }

    private fun connectTunnel(name: String, fingerprint: String) {
        askForNotifications()
        val size = screenSize()
        val q = settings.quality
        val info = Protocol.HelloInfo(
            "${Build.MANUFACTURER} ${Build.MODEL}", size.first, size.second, resources.displayMetrics.densityDpi,
            q.maxKbps, q.maxFps)
        lastRtt = -1
        sentSize = size
        Session.connectTunnel(name, fingerprint, info)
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
    /**
     * Scans the QR code in the PC app (Phones tab) with Google's code scanner,
     * which needs no camera permission, then connects to whichever of the
     * PC's addresses answers.
     */
    private fun scanQr() {
        val options = com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions.Builder()
            .setBarcodeFormats(com.google.mlkit.vision.barcode.common.Barcode.FORMAT_QR_CODE)
            .build()
        com.google.mlkit.vision.codescanner.GmsBarcodeScanning.getClient(this, options).startScan()
            .addOnSuccessListener { code ->
                val link = QrLink.parse(code.rawValue.orEmpty())
                if (link == null) {
                    Session.toast("That isn't an AndroScreen code. Open AndroScreen on the PC, Phones tab.")
                } else {
                    connectFromQr(link)
                }
            }
            .addOnFailureListener { e ->
                Session.toast("Couldn't open the QR scanner: ${e.message ?: "Google Play services is needed"}")
            }
    }

    private fun connectFromQr(link: QrLink) {
        // Remember (or forget) where this PC can be reached from the internet.
        settings.setInternetAddresses(link.fingerprint, link.internet)
        val local = link.addresses.map { QrLink.Endpoint(it, link.port) }
        // The internet addresses only work for a tablet that is already paired.
        val remote = if (paired.get(link.fingerprint) != null) link.internet else emptyList()
        reachAndConnect(link.name, local, remote, link.fingerprint)
    }

    /** "Connect to <last PC>": its local address first, then its internet addresses. */
    private fun connectLast(last: Settings.LastPc) {
        val fp = last.fingerprint
        val isPaired = fp != null && paired.get(fp) != null
        if (!isPaired) {
            connect(last.address, last.port, fp)
            return
        }
        val remote = settings.internetAddresses(fp!!)
        status.text = "Looking for ${last.name}…"
        status.setTextColor(TEXT_DIM)
        // The PC may be on another network than last time (a hotspot): ask
        // the network where it is now, and try that first.
        Thread {
            val here = try { Discovery.scan(applicationContext, 1000) } catch (e: Exception) { emptyList() }
            val local = here.filter { it.fingerprint == fp }.map { QrLink.Endpoint(it.address, it.port) } +
                QrLink.Endpoint(last.address, last.port)
            runOnUiThread { reachAndConnect(last.name, local.distinct(), remote, fp) }
        }.start()
    }

    /**
     * Tries every address at once and connects to the first one that
     * answers, preferring the local network over the internet.
     */
    private fun reachAndConnect(name: String, local: List<QrLink.Endpoint>, remote: List<QrLink.Endpoint>, fingerprint: String?) {
        status.text = "Looking for $name…"
        status.setTextColor(TEXT_DIM)
        Thread {
            val all = local + remote
            val ok = java.util.concurrent.ConcurrentHashMap.newKeySet<QrLink.Endpoint>()
            val threads = all.map { ep ->
                Thread {
                    try {
                        java.net.Socket().use { s ->
                            Networks.bindTo(this, ep.host)?.bindSocket(s)
                            s.connect(java.net.InetSocketAddress(ep.host, ep.port), if (ep in local) 2500 else 4000)
                            ok.add(ep)
                        }
                    } catch (ignored: Exception) {}
                }.also { it.start() }
            }
            threads.forEach { it.join() }
            val pick = all.firstOrNull { it in ok }
            runOnUiThread {
                val canPunch = pick == null && fingerprint != null && paired.get(fingerprint) != null
                if (canPunch && Session.state == Session.State.IDLE && Session.client == null) {
                    // Not on this network and no direct way in: punch through
                    // both routers (works when the PC allows internet access).
                    status.text = "Not on this network. Reaching $name through the internet (up to a minute)…"
                    status.setTextColor(TEXT_DIM)
                    connectTunnel(name, fingerprint!!)
                } else if (pick == null) {
                    status.text = if (remote.isEmpty()) {
                        "Couldn't reach $name. Make sure AndroScreen is sharing on the PC and both are on the same Wi-Fi or hotspot."
                    } else {
                        "Couldn't reach $name, on this network or over the internet. Make sure AndroScreen is sharing on the PC."
                    }
                    status.setTextColor(Color.rgb(252, 165, 165))
                } else if (Session.state == Session.State.IDLE) {
                    // Keep the box for the local address.
                    if (pick in local) hostField.setText(pick.host)
                    connect(pick.host, pick.port, fingerprint)
                }
            }
        }.start()
    }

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
        // Landscape only: always report it sideways (the activity may not
        // have turned yet). Otherwise the size as the screen stands now.
        return if (settings.orientation == Settings.Orientation.LANDSCAPE) maxOf(w, h) to minOf(w, h) else w to h
    }

    private fun applyOrientation() {
        requestedOrientation = when (settings.orientation) {
            Settings.Orientation.LANDSCAPE -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            Settings.Orientation.PORTRAIT -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
            Settings.Orientation.AUTO -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_FULL_USER
        }
    }

    private fun setOrientation(o: Settings.Orientation) {
        settings.orientation = o
        applyOrientation()
        menu.refresh()
    }

    /** Tells the PC when the screen turned, so the picture (and a second screen) turns too. */
    private var sentSize: Pair<Int, Int>? = null
    private var wasLive = false

    private fun reportScreenSize() {
        val c = Session.client ?: return
        if (Session.state != Session.State.STREAMING || inPip) return
        val size = screenSize()
        if (size == sentSize) return
        sentSize = size
        c.sendScreenSize(size.first, size.second)
    }

    // --- pairing (called on the connection thread) ---

    override fun confirmPairing(code: String, identityChanged: Boolean, needsPassword: Boolean): String? {
        // An empty Optional can't go through a SynchronousQueue; use a list.
        val answer = SynchronousQueue<List<String>>()
        runOnUiThread {
            val warning = if (identityChanged) {
                "\n\nWarning: a different PC used to answer at this address. Only continue if you reinstalled AndroScreen on it."
            } else ""
            val password = if (needsPassword) EditText(this).apply {
                hint = "PC password"
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
                isSingleLine = true
            } else null
            val builder = AlertDialog.Builder(this)
                .setTitle("Pair with this PC?")
                .setMessage(
                    "Check that the PC shows the same code:\n\n$code$warning" +
                        if (needsPassword) "\n\nThis PC also asks for its pairing password." else ""
                )
                .setCancelable(false)
                .setPositiveButton("Codes match") { _, _ -> answer.offer(listOf(password?.text?.toString().orEmpty())) }
                .setNegativeButton("Cancel") { _, _ -> answer.offer(emptyList()) }
            if (password != null) {
                builder.setView(FrameLayout(this).apply {
                    setPadding(px(24f), px(8f), px(24f), 0)
                    addView(password)
                })
            }
            builder.show()
                .findViewById<TextView>(android.R.id.message)?.textSize = 22f
            status.text = "Confirm the code on both the tablet and the PC"
        }
        return answer.poll(130, TimeUnit.SECONDS)?.firstOrNull()
    }

    // --- input mode ---

    private fun setInputMode(m: Settings.InputMode) {
        inputMode = m
        settings.inputMode = m
        gestures.cancel()
        menu.refresh()
        updateStats()
    }

    private fun showSettings() {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(px(24f), px(12f), px(24f), 0)
        }
        box.addView(label("Fingers on the PC's screen act as (the pen is always a pen)", 13f))
        val modes = RadioGroup(this)
        val ids = mutableMapOf<Int, Settings.InputMode>()
        val descriptions = mapOf(
            Settings.InputMode.TRACKPAD to "Trackpad: slide to move the pointer, tap to click, two fingers to scroll",
            Settings.InputMode.TOUCH to "Touch: like a touchscreen",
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
        fun <T> choices(title: String, values: List<T>, current: T, name: (T) -> String): Pair<RadioGroup, Map<Int, T>> {
            box.addView(label(title, 13f), spaced(top = 12f))
            val group = RadioGroup(this)
            val map = mutableMapOf<Int, T>()
            for (v in values) {
                val rb = RadioButton(this).apply {
                    id = View.generateViewId()
                    text = name(v)
                    isChecked = v == current
                }
                map[rb.id] = v
                group.addView(rb)
            }
            box.addView(group)
            return group to map
        }
        val (penTouch, penTouchIds) = choices("S Pen side button while the pen touches the screen",
            Settings.PenTouchButton.entries, settings.penTouchButton) { it.label }
        val (penHover, penHoverIds) = choices("S Pen side button clicked while the pen hovers",
            Settings.PenHoverButton.entries, settings.penHoverButton) { it.label }
        fun check(text: String, value: Boolean) = CheckBox(this).apply {
            this.text = text
            isChecked = value
            box.addView(this)
        }
        val pip = check("Shrink to a floating window when I leave the app", settings.autoPip)
        val statsBox = check("Show size and delay in the corner", settings.showStats)
        val reconnect = check("Reconnect by itself if the connection drops", settings.autoReconnect)
        val clip = check("Share the clipboard with the PC", settings.shareClipboard)
        val adapt = check("Show tools for the app I'm using on the PC", settings.adaptToApp)
        val auto = check("Connect to the last PC when the app opens", settings.autoConnect)

        AlertDialog.Builder(this)
            .setTitle("Settings")
            .setView(ScrollView(this).apply { addView(box) })
            .setPositiveButton("Save") { _, _ ->
                ids[modes.checkedRadioButtonId]?.let { setInputMode(it) }
                qIds[qualities.checkedRadioButtonId]?.let { settings.quality = it }
                penTouchIds[penTouch.checkedRadioButtonId]?.let { settings.penTouchButton = it }
                penHoverIds[penHover.checkedRadioButtonId]?.let { settings.penHoverButton = it }
                settings.trackpadSpeed = 0.5f + speed.progress / 10f
                gestures.speed = settings.trackpadSpeed
                settings.autoPip = pip.isChecked
                settings.showStats = statsBox.isChecked
                settings.autoReconnect = reconnect.isChecked
                settings.shareClipboard = clip.isChecked
                settings.adaptToApp = adapt.isChecked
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
        menu.close()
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
        if (inPip) { gestures.cancel(); releasePen() }
        refresh()
    }

    // --- back, keys ---

    private fun onBack() {
        val live = Session.state == Session.State.STREAMING || Session.state == Session.State.RECONNECTING
        when {
            keyboard.isShowing -> keyboard.hide()
            menu.isOpen -> menu.close()
            drawing -> setDrawing(false)
            presenting -> setPresenting(false)
            writePanel.visibility == View.VISIBLE -> toggleWrite()
            live -> confirmDisconnect()
            else -> finish()
        }
    }

    @Deprecated("Android 13+ uses the OnBackInvokedCallback registered in onCreate")
    override fun onBackPressed() = onBack()

    private fun confirmDisconnect() {
        AlertDialog.Builder(this)
            .setTitle("Disconnect from the PC?")
            .setPositiveButton("Disconnect") { _, _ -> Session.disconnect() }
            .setNeutralButton("Minimize") { _, _ -> minimize() }
            .setNegativeButton("Stay", null)
            .show()
    }

    /** A hardware keyboard on the tablet types on the PC. */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (presenting && Session.state == Session.State.STREAMING &&
            (event.keyCode == KeyEvent.KEYCODE_VOLUME_DOWN || event.keyCode == KeyEvent.KEYCODE_VOLUME_UP)) {
            // The volume keys work as a clicker: down = next slide, up = back.
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                slide(if (event.keyCode == KeyEvent.KEYCODE_VOLUME_DOWN) Presenter.Action.NEXT else Presenter.Action.BACK)
            }
            return true
        }
        if (!inPip && Session.volumeKeysGoToPc &&
            (event.keyCode == KeyEvent.KEYCODE_VOLUME_DOWN || event.keyCode == KeyEvent.KEYCODE_VOLUME_UP)) {
            // The tablet's volume buttons turn the PC's volume (held: keeps going).
            if (event.action == KeyEvent.ACTION_DOWN) {
                Session.mediaKey(if (event.keyCode == KeyEvent.KEYCODE_VOLUME_UP) Protocol.KEY_VOLUME_UP else Protocol.KEY_VOLUME_DOWN)
            }
            return true
        }
        val typingHere = writePanel.visibility == View.VISIBLE && writeField.hasFocus()
        if (Session.state == Session.State.STREAMING && !inPip && !typingHere && keyboard.forwardKey(event)) return true
        return super.dispatchKeyEvent(event)
    }

    // --- layout and input ---

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        root.post { layoutSurface(); reportScreenSize() }
        Session.displayRotated()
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
        resetZoom()
        lp.width = w
        lp.height = h
        lp.gravity = Gravity.CENTER
        surfaceView.layoutParams = lp
        drawLayer.layoutParams = FrameLayout.LayoutParams(w, h, Gravity.CENTER)
        gestures.setSize(w, h)
    }

    private fun onSurfaceTouch(v: View, e: MotionEvent): Boolean {
        val c = Session.client ?: return false
        if (Session.state != Session.State.STREAMING || inPip) return true
        if (menu.isOpen) menu.close()
        if (locked) return true
        if (presenting) {
            onPresentTouch(c, v, e)
            return true
        }
        // The pen always acts as a pen, and while it is down the palm is
        // ignored. Fingers follow the chosen mode.
        val pen = (0 until e.pointerCount).any { isPen(e, it) }
        if (inputMode == Settings.InputMode.TOUCH || pen) {
            fun send(i: Int, action: Int) {
                if (!pen || isPen(e, i)) sendPointer(c, v, e, i, action)
            }
            if (pen) gestures.cancel()
            when (e.actionMasked) {
                MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> send(e.actionIndex, Protocol.TOUCH_DOWN)
                MotionEvent.ACTION_MOVE -> for (i in 0 until e.pointerCount) send(i, Protocol.TOUCH_MOVE)
                MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> send(e.actionIndex, Protocol.TOUCH_UP)
                MotionEvent.ACTION_CANCEL -> for (i in 0 until e.pointerCount) send(i, Protocol.TOUCH_CANCEL)
            }
            return true
        }
        gestures.setSize(v.width, v.height)
        // Gestures work in on-screen pixels, so a zoomed picture doesn't
        // change pointer speed or the pinch.
        fun sx(i: Int) = e.getX(i) * zoomScale + zoomTx
        fun sy(i: Int) = e.getY(i) * zoomScale + zoomTy
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val i = e.actionIndex
                gestures.down(e.getPointerId(i), sx(i), sy(i), e.eventTime)
            }
            MotionEvent.ACTION_MOVE -> {
                val pts = HashMap<Int, FloatArray>()
                for (i in 0 until e.pointerCount) pts[e.getPointerId(i)] = floatArrayOf(sx(i), sy(i))
                gestures.move(pts)
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP ->
                gestures.up(e.getPointerId(e.actionIndex), e.eventTime)
            MotionEvent.ACTION_CANCEL -> gestures.cancel()
        }
        return true
    }

    private fun penHoverClick(c: StreamClient) {
        when (settings.penHoverButton) {
            Settings.PenHoverButton.RIGHT_CLICK -> {
                c.sendMouse(Protocol.MOUSE_BUTTON_DOWN, Protocol.MOUSE_RIGHT, 0f, 0f, 0f)
                c.sendMouse(Protocol.MOUSE_BUTTON_UP, Protocol.MOUSE_RIGHT, 0f, 0f, 0f)
            }
            Settings.PenHoverButton.UNDO -> c.sendShortcut(Protocol.MOD_CTRL, 'Z'.code)
            Settings.PenHoverButton.MIDDLE_CLICK -> {
                c.sendMouse(Protocol.MOUSE_BUTTON_DOWN, Protocol.MOUSE_MIDDLE, 0f, 0f, 0f)
                c.sendMouse(Protocol.MOUSE_BUTTON_UP, Protocol.MOUSE_MIDDLE, 0f, 0f, 0f)
            }
            Settings.PenHoverButton.DRAW -> setDrawing(!drawing)
            Settings.PenHoverButton.NOTHING -> return
        }
        surfaceView.performHapticFeedback(android.view.HapticFeedbackConstants.CONTEXT_CLICK)
    }

    /** Pen hovering above the screen (S Pen and other active styluses). */
    private fun onSurfaceHover(v: View, e: MotionEvent): Boolean {
        val c = Session.client ?: return false
        if (!isPen(e, 0)) return false
        if (locked || inPip) return true
        // A click of the side button while the pen hovers runs the chosen action.
        val pressed = (e.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY) != 0
        if (pressed && !penWasPressed) {
            if (presenting) slide(Presenter.Action.NEXT) else penHoverClick(c)
        }
        penWasPressed = pressed
        if (presenting) {
            val hoverMove = e.actionMasked == MotionEvent.ACTION_HOVER_ENTER || e.actionMasked == MotionEvent.ACTION_HOVER_MOVE
            if (hoverMove && penTool != Presenter.PenTool.DRAW) {
                c.sendMouse(Protocol.MOUSE_MOVE_ABSOLUTE, 0, (e.x / v.width).coerceIn(0f, 1f),
                    (e.y / v.height).coerceIn(0f, 1f), 0f)
            }
            return true
        }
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
        val pressed = (e.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY) != 0
        var buttons = 0
        var toolOut = tool
        if (pressed && tool == Protocol.TOOL_PEN && e.actionMasked != MotionEvent.ACTION_HOVER_MOVE) {
            // While touching: Windows' pen side button (right-click), the eraser, or nothing.
            when (settings.penTouchButton) {
                Settings.PenTouchButton.RIGHT_CLICK -> buttons = Protocol.BUTTON_BARREL
                Settings.PenTouchButton.ERASER -> toolOut = Protocol.TOOL_ERASER
                Settings.PenTouchButton.NOTHING -> {}
            }
        }
        val x = (e.getX(i) / v.width).coerceIn(0f, 1f)
        val y = (e.getY(i) / v.height).coerceIn(0f, 1f)
        c.sendTouch(action, e.getPointerId(i) and 0xff, toolOut, buttons, x, y, e.getPressure(i).coerceIn(0f, 1f))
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
    private inner class MouseOut : MouseSink {
        override fun zoom(factor: Float, focusX: Float, focusY: Float, dx: Float, dy: Float) {
            val next = (zoomScale * factor).coerceIn(1f, MAX_ZOOM)
            val f = next / zoomScale
            // Keep the spot between the fingers under the fingers.
            zoomTx = focusX - f * (focusX - zoomTx) + dx
            zoomTy = focusY - f * (focusY - zoomTy) + dy
            zoomScale = next
            applyZoom()
        }
        override fun combo(action: Int, mods: Int, key: Int) {
            Session.client?.sendCombo(action, mods, key)
        }
        override fun feedback() {
            surfaceView.performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
        }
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
        private const val MAX_ZOOM = 4f
        private const val PICK_FILES = 7
        private const val CAPTURE_PERMISSION = 11
        private val BACKGROUND = Color.rgb(11, 15, 25)
        private val SURFACE_2 = Color.rgb(55, 65, 81)
        private val ACCENT = Color.rgb(37, 99, 235)
        private val DANGER = Color.rgb(185, 28, 28)
        private val TEXT_DIM = Color.rgb(156, 163, 175)
    }
}
