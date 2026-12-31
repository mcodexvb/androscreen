package dev.androscreen.client

import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log

/**
 * The connection to the PC. Lives for the whole process, not just the
 * screen, so the session survives minimizing, picture-in-picture and
 * rotation. A foreground service ([ConnectionService]) keeps the process
 * alive while connected.
 */
object Session {
    enum class State { IDLE, CONNECTING, STREAMING, RECONNECTING }

    /** What the screen shows. All calls arrive on the main thread. */
    interface Ui {
        fun onStateChanged()
        fun onVideoSize(width: Int, height: Int)
        fun onRoundTrip(ms: Long)
        /** Blocks the connection thread until the user answers. Called off the main thread. */
        fun confirmPairing(code: String, identityChanged: Boolean, needsPassword: Boolean): String?
        /** The app in front on the PC changed. */
        fun onAppContext(previous: AppTools.Context?, now: AppTools.Context) {}
    }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var app: Context
    private val settings by lazy { Settings(app) }
    private val paired by lazy { PairedHosts(app) }

    @Volatile var ui: Ui? = null
    var state = State.IDLE
        private set
    var client: StreamClient? = null
        private set
    /** Why the last session ended, for the connect screen. */
    var message: String = ""
        private set
    var videoWidth = 0
        private set
    var videoHeight = 0
        private set
    /** Seconds until the next reconnect attempt, while [State.RECONNECTING]. */
    var retryIn = 0
        private set

    /** Where to connect. With [tunnel], [first] is the PC's name and the address comes from hole punching. */
    private data class Target(
        val first: String,
        val second: Int,
        val info: Protocol.HelloInfo,
        val fingerprint: String?,
        val tunnel: Boolean = false,
    )
    private var target: Target? = null
    private var attempt = 0
    private var reconnectStarted = 0L
    private val retry = Runnable { tick() }
    /** Tells callbacks of the current client from those of one already replaced. */
    private var generation = 0

    fun init(context: Context) {
        if (!::app.isInitialized) app = context.applicationContext
        Transfers.init(context)
    }

    /** Where a [FileLink] to the PC on screen can connect. */
    class FileEndpoint(val host: String, val port: Int, val fingerprint: String)

    /** Null without a screen session, or when it runs through a tunnel (which carries one connection only). */
    fun fileEndpoint(): FileEndpoint? {
        val t = target ?: return null
        val c = client ?: return null
        val fp = c.peerFingerprint ?: return null
        if (state != State.STREAMING || t.tunnel || !Networks.isLocalAddressLiteral(c.address)) return null
        return FileEndpoint(c.address, c.portNumber, fp)
    }

    val hostName: String get() = client?.hostName ?: target?.first ?: ""

    fun connect(host: String, port: Int, info: Protocol.HelloInfo, fingerprint: String? = null) {
        if (client != null) return
        main.removeCallbacks(retry)
        target = Target(host, port, info, fingerprint)
        attempt = 0
        message = "Connecting to $host…"
        start()
        ConnectionService.start(app)
    }

    /**
     * Connects to a paired PC on another network through hole punching (see
     * [Punch]); reconnects punch again.
     */
    fun connectTunnel(name: String, fingerprint: String, info: Protocol.HelloInfo) {
        if (client != null || punching) return
        main.removeCallbacks(retry)
        target = Target(name, 0, info, fingerprint, tunnel = true)
        attempt = 0
        message = "Reaching $name through the internet…"
        start()
        ConnectionService.start(app)
    }

    /** A hole punch is in progress (no client yet). */
    @Volatile private var punching = false

    /** The user ended the session. */
    // --- camera and microphone for the PC ---

    private var camera: CameraStreamer? = null
    private var mic: MicStreamer? = null
    var cameraFront = false
        private set
    val cameraOn: Boolean get() = camera != null
    val micOn: Boolean get() = mic != null

    /** The PC's sound plays on the tablet (remembered for next time). */
    val pcSoundOn: Boolean get() = settings.pcSound

    val recording: Boolean get() = client?.recording == true

    fun toggleRecording() {
        val c = client ?: return
        if (c.recording) {
            val msg = c.stopRecording()
            if (msg != null) toast(msg)
        } else {
            c.startRecording()
            if (c.recording) toast("Recording. Tap Record again to stop; it's saved in Movies/AndroScreen.")
        }
        ui?.onStateChanged()
    }

    /** The PC's own screen is blanked (this session only). */
    var privacyOn = false
        private set

    fun setPrivacy(on: Boolean) {
        val c = client ?: return
        privacyOn = on
        c.sendPrivacy(on)
        ui?.onStateChanged()
    }

    fun setPcSound(on: Boolean) {
        settings.pcSound = on
        client?.sendPcSound(on, settings.mutePcSpeakers)
        ui?.onStateChanged()
    }

    /** Sound only here: the PC's own speakers stay quiet while it plays on the tablet. */
    val mutePcSpeakers: Boolean get() = settings.mutePcSpeakers

    fun setMutePcSpeakers(on: Boolean) {
        settings.mutePcSpeakers = on
        if (settings.pcSound) client?.sendPcSound(true, on)
        ui?.onStateChanged()
    }

    val volumeKeysToPc: Boolean get() = settings.volumeKeysToPc

    fun setVolumeKeysToPc(on: Boolean) {
        settings.volumeKeysToPc = on
        ui?.onStateChanged()
    }

    /** The tablet's volume buttons go to the PC, unless the sound plays only here. */
    val volumeKeysGoToPc: Boolean
        get() = settings.volumeKeysToPc && state == State.STREAMING &&
            !(settings.pcSound && settings.mutePcSpeakers)

    /** Presses a media key on the PC (volume, play/pause, next, previous). */
    fun mediaKey(key: Int) {
        client?.sendKey(key)
    }

    /** Call only with the CAMERA permission granted, while the app is on screen. */
    fun startCamera(front: Boolean = cameraFront) {
        val c = client ?: return
        stopCamera()
        cameraFront = front
        ConnectionService.setCapture(app, camera = true, mic = mic != null)
        camera = CameraStreamer(app, c, front) { msg ->
            main.post {
                camera = null
                ConnectionService.setCapture(app, camera = false, mic = mic != null)
                toast(msg)
                ui?.onStateChanged()
            }
        }.also { it.start() }
        ui?.onStateChanged()
    }

    fun displayRotated() = camera?.displayRotated()

    fun stopCamera() {
        camera?.stop()
        camera = null
        ConnectionService.setCapture(app, camera = false, mic = mic != null)
        ui?.onStateChanged()
    }

    /** Call only with the RECORD_AUDIO permission granted, while the app is on screen. */
    fun startMic() {
        val c = client ?: return
        if (mic != null) return
        ConnectionService.setCapture(app, camera = camera != null, mic = true)
        mic = MicStreamer(c) { msg ->
            main.post {
                mic = null
                ConnectionService.setCapture(app, camera = camera != null, mic = false)
                toast(msg)
                ui?.onStateChanged()
            }
        }.also { it.start() }
        ui?.onStateChanged()
    }

    fun stopMic() {
        mic?.stop()
        mic = null
        ConnectionService.setCapture(app, camera = camera != null, mic = false)
        ui?.onStateChanged()
    }

    private fun stopCapture() {
        camera?.stop(); camera = null
        mic?.stop(); mic = null
    }

    fun disconnect(reason: String = "Disconnected") {
        stopCapture()
        main.removeCallbacks(retry)
        target = null
        privacyOn = false
        val c = client
        client = null
        c?.stop()
        message = reason
        setState(State.IDLE)
        ConnectionService.stop(app)
    }

    private fun start() {
        val t = target ?: return
        displays = emptyList()
        appContext = null
        setState(if (attempt == 0) State.CONNECTING else State.RECONNECTING)
        generation += 1
        if (!t.tunnel && attempt > 0 && t.fingerprint != null) {
            // Reconnecting: the tablet (or PC) may have moved to another
            // network. Look for the PC first and follow it to its new address.
            val gen = generation
            Thread {
                val here = try { Discovery.scan(app, 800) } catch (e: Exception) { emptyList() }
                val f = here.firstOrNull { it.fingerprint == t.fingerprint }
                main.post {
                    if (gen != generation || target !== t) return@post
                    val next = if (f != null) t.copy(first = f.address, second = f.port) else t
                    if (f != null && f.address != t.first) Log.i(TAG, "the PC is now at ${f.address}")
                    target = next
                    client = StreamClient(app, next.first, next.second, next.info, paired, Bound(generation), next.fingerprint)
                        .also { it.start() }
                }
            }.start()
            return
        }
        if (!t.tunnel) {
            client = StreamClient(app, t.first, t.second, t.info, paired, Bound(generation), t.fingerprint).also { it.start() }
            return
        }
        val gen = generation
        val token = t.fingerprint?.let { paired.get(it)?.token }
        if (token.isNullOrEmpty()) {
            ended(SetupException("Pair with this PC on the same network first."), false)
            return
        }
        punching = true
        Thread {
            val relay = t.fingerprint?.let { settings.relay(it) }
            // With a relay to fall back on, don't wait as long for the punch.
            var result = try { Result.success(Punch.open(token, if (relay != null) 20_000 else 45_000)) }
                catch (e: Exception) { Result.failure(e) }
            // Hole punching failed: the PC's cloud relay is the last resort.
            if (result.isFailure && relay != null) {
                Log.i(TAG, "hole punching failed (${result.exceptionOrNull()?.message}); trying the relay")
                main.post { if (gen == generation) { message = "Reaching ${t.first} through the relay…"; ui?.onStateChanged() } }
                val viaRelay = try { Result.success(Punch.openRelay(relay, token)) } catch (e: Exception) { Result.failure(e) }
                result = if (viaRelay.isSuccess) viaRelay else Result.failure(
                    SetupException("${result.exceptionOrNull()?.message}. ${viaRelay.exceptionOrNull()?.message}"))
            }
            main.post {
                punching = false
                if (gen != generation || target !== t) return@post
                result.fold(
                    onSuccess = { port ->
                        client = StreamClient(app, "127.0.0.1", port, t.info, paired, Bound(generation), t.fingerprint)
                            .also { it.start() }
                    },
                    // A failed punch is worth retrying while reconnecting
                    // (the networks may have changed), not on a first try.
                    onFailure = { e ->
                        val why = e.message ?: "$e"
                        ended(if (attempt == 0) SetupException(why) else java.io.IOException(why), false)
                    },
                )
            }
        }.start()
    }

    private fun setState(s: State) {
        state = s
        ui?.onStateChanged()
        Transfers.sessionChanged()
        ConnectionService.update(app)
    }

    private fun tick() {
        if (target == null) return
        retryIn -= 1
        if (retryIn <= 0) {
            start()
        } else {
            ui?.onStateChanged()
            main.postDelayed(retry, 1000)
        }
    }

    /** Callbacks from one client; ignored once that client has been replaced. */
    private class Bound(val gen: Int) : StreamClient.Listener {
        private fun current() = gen == generation && client != null

        override fun confirmPairing(code: String, identityChanged: Boolean, needsPassword: Boolean): String? =
            ui?.confirmPairing(code, identityChanged, needsPassword)

        override fun onPaired(hostName: String) {
            main.post { if (current()) { message = "Paired with $hostName"; ui?.onStateChanged() } }
        }

        override fun onStreamConfig(width: Int, height: Int) {
            main.post { if (current()) streaming(width, height) }
        }

        override fun onRoundTrip(ms: Long) {
            main.post { if (current()) ui?.onRoundTrip(ms) }
        }

        override fun onDisconnected(error: Throwable?, streamed: Boolean) {
            main.post { if (current()) ended(error, streamed) }
        }

        override fun onClipboard(text: String) {
            main.post { if (current()) clipboardFromPc(text) }
        }

        override fun onNotice(text: String) {
            main.post {
                if (current()) {
                    // The PC refused privacy mode: show the button as off again.
                    if (privacyOn && (text.startsWith("Privacy mode didn't start") || text.contains("privacy mode is off"))) {
                        privacyOn = false
                        ui?.onStateChanged()
                    }
                    toast(text)
                }
            }
        }

        override fun onDisplays(names: List<String>, current: Int) {
            main.post {
                if (current()) {
                    displays = names
                    currentDisplay = current
                    ui?.onStateChanged()
                }
            }
        }

        override fun onPcLocked(locked: Boolean, canUnlock: Boolean) {
            main.post {
                if (current()) {
                    pcLocked = locked
                    Session.canUnlock = canUnlock
                    ui?.onStateChanged()
                }
            }
        }

        override fun onAppContext(context: AppTools.Context) {
            main.post {
                if (current()) {
                    val previous = appContext
                    appContext = context
                    ui?.onAppContext(previous, context)
                }
            }
        }

        override fun onFileLinkWanted() {
            main.post { if (current()) Transfers.openForSession() }
        }

        override fun onFileReceived(name: String) {
            main.post { toast("Received $name (in Downloads/AndroScreen)") }
        }

        override fun onFileSent(name: String, error: String?) {
            main.post { if (error != null) toast("Could not send $name: $error") }
        }
    }

    /** The app in front on the PC, once the PC has said. */
    var appContext: AppTools.Context? = null
        private set

    /** Mirror mode: the PC's monitors (empty if there's only one, or in second-screen mode). */
    var displays: List<String> = emptyList()
        private set
    /** The PC is locked (Win+L), and whether it can be unlocked from here. */
    var pcLocked = false
    var canUnlock = false
    var currentDisplay = 0
        private set

    fun selectDisplay(i: Int) {
        currentDisplay = i
        client?.selectDisplay(i)
    }

    /** The text both clipboards had last, so a change isn't sent back where it came from. */
    private var lastClip: String? = null

    private fun clipboardFromPc(text: String) {
        if (!settings.shareClipboard) return
        lastClip = text
        val cm = app.getSystemService(Context.CLIPBOARD_SERVICE) as android.content.ClipboardManager
        cm.setPrimaryClip(android.content.ClipData.newPlainText("Copied on the PC", text))
    }

    /** Sends the tablet's clipboard to the PC if it changed. Call while the app has focus. */
    fun clipboardToPc(force: Boolean = false) {
        val c = client ?: return
        if (!settings.shareClipboard && !force) return
        val cm = app.getSystemService(Context.CLIPBOARD_SERVICE) as android.content.ClipboardManager
        val text = try {
            cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(app)?.toString()
        } catch (e: Exception) { null } ?: return
        if (text.isEmpty() || (!force && text == lastClip)) return
        lastClip = text
        c.sendClipboard(text)
        if (force) toast("Clipboard sent to the PC")
    }

    fun toast(text: String) {
        android.widget.Toast.makeText(app, text, android.widget.Toast.LENGTH_LONG).show()
    }

    private fun streaming(width: Int, height: Int) {
        videoWidth = width
        videoHeight = height
        attempt = 0
        val t = target
        val c = client
        if (t != null && c != null) {
            val old = settings.lastPc
            val fp = c.peerFingerprint
            // Keep the local address as "last used" when this session came in
            // over the internet; the internet addresses are stored per PC.
            settings.lastPc = if ((t.tunnel || !Networks.isLocalAddress(t.first)) && old != null && old.fingerprint == fp) {
                old.copy(name = c.hostName ?: old.name)
            } else {
                Settings.LastPc(t.first, t.second, c.hostName ?: t.first, fp)
            }
        }
        if (state != State.STREAMING) {
            if (settings.pcSound) c?.sendPcSound(true, settings.mutePcSpeakers)
            // A reconnect brings privacy mode back; a new session starts without it.
            if (privacyOn) c?.sendPrivacy(true)
            setState(State.STREAMING)
        }
        ui?.onVideoSize(width, height)
    }

    private fun ended(error: Throwable?, streamed: Boolean) {
        pcLocked = false
        canUnlock = false
        if (target == null) return
        // The camera and microphone belong to the connection that ended.
        stopCapture()
        client = null
        val reason = when (error) {
            null -> "The PC ended the session."
            is HostClosedException -> error.message ?: "The PC ended the session."
            is SetupException -> error.message ?: "Could not connect."
            else -> "Connection lost: ${error.message ?: error.javaClass.simpleName}"
        }
        Log.i(TAG, "session ended: $reason")
        // A paired PC's internet address didn't let us in directly (no
        // forwarded port): punch through instead.
        val t = target
        val fp = t?.fingerprint
        if (t != null && !t.tunnel && !streamed && attempt == 0 && error != null &&
            error !is HostClosedException && fp != null && paired.get(fp) != null &&
            !Networks.isLocalAddress(t.first)
        ) {
            val name = settings.lastPc?.takeIf { it.fingerprint == fp }?.name ?: t.first
            Log.i(TAG, "direct internet connection failed; trying hole punching")
            target = Target(name, 0, t.info, fp, tunnel = true)
            message = "Reaching $name through the internet…"
            start()
            return
        }
        val retryable = error != null && error !is HostClosedException && error !is SetupException
        val wasWorking = streamed || state == State.RECONNECTING
        if (settings.autoReconnect && retryable && wasWorking) {
            if (attempt == 0) reconnectStarted = System.currentTimeMillis()
            if (System.currentTimeMillis() - reconnectStarted < GIVE_UP_MS) {
                attempt += 1
                retryIn = BACKOFF_S[(attempt - 1).coerceAtMost(BACKOFF_S.size - 1)]
                message = reason
                setState(State.RECONNECTING)
                main.postDelayed(retry, 1000)
                return
            }
        }
        target = null
        privacyOn = false
        message = reason
        setState(State.IDLE)
        ConnectionService.stop(app)
    }

    private const val TAG = "AndroScreen"
    private const val GIVE_UP_MS = 2 * 60 * 1000L
    private val BACKOFF_S = intArrayOf(1, 2, 3, 5, 8, 10)
}

/** Keeps the app alive while connected and shows a notification with Disconnect. */
class ConnectionService : android.app.Service() {
    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_DISCONNECT) {
            Session.disconnect()
            return START_NOT_STICKY
        }
        val n = notification(this)
        try {
            foreground = true
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                // Android needs the camera and microphone types to keep them
                // running while the app is in the background (picture-in-picture).
                var type = android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
                if (captureCamera) type = type or android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
                if (captureMic) type = type or android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                try {
                    startForeground(ID, n, type)
                } catch (e: SecurityException) {
                    // Camera/mic type refused (e.g. permission just revoked): keep the session.
                    Log.w("AndroScreen", "camera/microphone service type refused", e)
                    startForeground(ID, n, android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
                }
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(ID, n, android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
            } else {
                startForeground(ID, n)
            }
        } catch (e: Exception) {
            Log.w("AndroScreen", "could not run in the foreground", e)
            stopSelf()
        }
        // The session may have ended before the service got going.
        if (Session.state == Session.State.IDLE) stopSelf()
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        foreground = false
        super.onDestroy()
    }

    /** Swiping the app away from Recents ends the session. */
    override fun onTaskRemoved(rootIntent: Intent?) {
        Session.disconnect()
        stopSelf()
    }

    companion object {
        private const val ID = 1
        private const val CHANNEL = "connection"
        private const val ACTION_DISCONNECT = "dev.androscreen.client.DISCONNECT"
        private var running = false
        /** Stopping a service before it called startForeground crashes the app, so wait for that. */
        @Volatile private var foreground = false

        fun start(context: Context) {
            try {
                context.startForegroundService(Intent(context, ConnectionService::class.java))
                running = true
            } catch (e: Exception) {
                Log.w("AndroScreen", "could not start the connection service", e)
            }
        }

        @Volatile private var captureCamera = false
        @Volatile private var captureMic = false

        /** Updates the service's types for the camera and microphone. */
        fun setCapture(context: Context, camera: Boolean, mic: Boolean) {
            if (camera == captureCamera && mic == captureMic) return
            captureCamera = camera
            captureMic = mic
            if (running) start(context)
        }

        fun stop(context: Context) {
            captureCamera = false
            captureMic = false
            if (!running) return
            running = false
            // If it hasn't started yet, onStartCommand sees the session is over and stops itself.
            if (foreground) context.stopService(Intent(context, ConnectionService::class.java))
        }

        /** Refreshes the notification text. */
        fun update(context: Context) {
            if (!running || Session.state == Session.State.IDLE) return
            val nm = context.getSystemService(android.app.NotificationManager::class.java)!!
            try { nm.notify(ID, notification(context)) } catch (ignored: SecurityException) {}
        }

        private fun notification(context: Context): android.app.Notification {
            val nm = context.getSystemService(android.app.NotificationManager::class.java)!!
            if (nm.getNotificationChannel(CHANNEL) == null) {
                nm.createNotificationChannel(
                    android.app.NotificationChannel(CHANNEL, "Connection", android.app.NotificationManager.IMPORTANCE_LOW)
                        .apply { description = "Shown while the tablet is connected to a PC" }
                )
            }
            val flags = android.app.PendingIntent.FLAG_IMMUTABLE or android.app.PendingIntent.FLAG_UPDATE_CURRENT
            val open = android.app.PendingIntent.getActivity(
                context, 0,
                Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                flags,
            )
            val disconnect = android.app.PendingIntent.getService(
                context, 1,
                Intent(context, ConnectionService::class.java).setAction(ACTION_DISCONNECT),
                flags,
            )
            val text = when (Session.state) {
                Session.State.STREAMING -> "Connected to ${Session.hostName}"
                Session.State.RECONNECTING -> "Connection lost. Reconnecting…"
                else -> "Connecting…"
            }
            return android.app.Notification.Builder(context, CHANNEL)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(context.getString(R.string.app_name))
                .setContentText(text)
                .setContentIntent(open)
                .setOngoing(true)
                .addAction(
                    android.app.Notification.Action.Builder(null, "Disconnect", disconnect).build()
                )
                .build()
        }
    }
}
