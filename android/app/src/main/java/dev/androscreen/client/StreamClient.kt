package dev.androscreen.client

import android.util.Log
import org.json.JSONObject
import java.nio.ByteBuffer
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean

/** The PC ended the session and said why. Not worth retrying automatically. */
class HostClosedException(message: String) : java.io.IOException(message)

/** Pairing or version problems: retrying won't help until the user acts. */
class SetupException(message: String) : java.io.IOException(message)

/**
 * Connects to the PC host, feeds the H.264 stream to [decoder] and sends
 * input back. All callbacks arrive on background threads.
 */
class StreamClient(
    private val context: android.content.Context,
    private val host: String,
    private val port: Int,
    private val helloInfo: Protocol.HelloInfo,
    private val paired: PairedHosts,
    private val listener: Listener,
    /** From a scanned QR code: the PC's certificate fingerprint (hex), or null. */
    private val expectedFingerprint: String? = null,
) {
    interface Listener {
        /**
         * First connection to this PC: show [code] and wait until the user
         * confirms the PC shows the same code. Returns null if they cancel,
         * otherwise the PC password they typed ("" unless [needsPassword]).
         * [identityChanged] means a different PC used to answer at this address.
         */
        fun confirmPairing(code: String, identityChanged: Boolean, needsPassword: Boolean): String?
        fun onPaired(hostName: String)
        /** The host told us the video size (at the start, and again if the PC's screen changes). */
        fun onStreamConfig(width: Int, height: Int)
        fun onRoundTrip(ms: Long)
        /** [streamed] is true if video had started, i.e. this was a working session that dropped. */
        fun onDisconnected(error: Throwable?, streamed: Boolean)
        /** Text was copied on the PC. */
        fun onClipboard(text: String) {}
        /** The PC has something to tell the user. */
        fun onNotice(text: String) {}
        /** A file from the PC was saved in Downloads/AndroScreen. */
        fun onFileReceived(name: String) {}
        /** Mirror mode: the PC's monitors, and which one is shown. */
        fun onDisplays(names: List<String>, current: Int) {}
        /** The app in front on the PC changed. */
        fun onAppContext(context: AppTools.Context) {}
        /** A file finished sending (or failed, with [error]). */
        fun onFileSent(name: String, error: String?) {}
        /** Files are waiting on the PC for a [FileLink]. */
        fun onFileLinkWanted() {}
        /** The PC was locked or unlocked; [canUnlock] if it can be unlocked from here. */
        fun onPcLocked(locked: Boolean, canUnlock: Boolean) {}
    }

    /** When the user last tapped Unlock; challenges are only signed shortly after. */
    @Volatile private var unlockAskedAt = 0L

    /** Ask the PC to show its lock screen here so the user can unlock it. */
    fun requestUnlock() {
        unlockAskedAt = android.os.SystemClock.elapsedRealtime()
        send(Protocol.UNLOCK_REQUEST, ByteArray(0))
    }

    private val incoming = IncomingFiles(context)
    private var nextFileId = 0

    val decoder = VideoDecoder(
        onNeedKeyframe = { send(Protocol.REQUEST_KEYFRAME, ByteArray(0)) },
        onPause = { send(Protocol.VIDEO_PAUSE, byteArrayOf(if (it) 1 else 0)) },
    )
    val address: String get() = host
    val portNumber: Int get() = port
    /** The PC's name once known (paired PCs, or after pairing). */
    @Volatile var hostName: String? = null
    /** The PC's certificate fingerprint (hex), once the TLS handshake is done. */
    @Volatile var peerFingerprint: String? = null
        private set

    private val running = AtomicBoolean(false)
    private var socket: java.net.Socket? = null
    private var out: DataOutputStream? = null
    private val queue = java.util.concurrent.LinkedBlockingQueue<Protocol.Frame>()
    @Volatile private var cameraSkipping = false
    private var writer: Thread? = null

    fun start() {
        running.set(true)
        Thread({ run() }, "androscreen-reader").start()
    }

    @Volatile private var pcSound: PcSoundPlayer? = null
    @Volatile private var audioConfig: Recorder.AudioConfig? = null
    @Volatile private var lastConfig: Protocol.VideoPacket? = null
    @Volatile private var videoSize = 0 to 0
    @Volatile private var recorder: Recorder? = null
    val recording: Boolean get() = recorder != null

    /** Starts recording the session on the tablet. */
    fun startRecording() {
        if (recorder != null) return
        val (w, h) = videoSize
        if (w == 0) return
        val r = Recorder(context, w, h, if (pcSound != null) audioConfig else null)
        lastConfig?.let { r.video(it) }
        recorder = r
        // Recording starts at the next keyframe; ask for one now.
        send(Protocol.REQUEST_KEYFRAME, ByteArray(0))
    }

    /** Stops recording; returns where the file went, or an error to show. */
    fun stopRecording(): String? {
        val r = recorder ?: return null
        recorder = null
        val saved = r.finish()
        return when {
            saved != null -> "Recording saved in $saved"
            r.failed != null -> "Recording failed: ${r.failed}"
            else -> "Nothing was recorded."
        }
    }

    /** Blank the PC's own monitors (or show them again). */
    fun sendPrivacy(on: Boolean) = send(Protocol.PRIVACY, byteArrayOf(if (on) 1 else 0))

    /** Ask the PC for its sound (or to stop sending it). */
    fun sendPcSound(on: Boolean, mutePc: Boolean = false) {
        if (!on) { pcSound?.stop(); pcSound = null }
        val state = JSONObject().put("on", on).put("mute_pc", on && mutePc)
        send(Protocol.PC_AUDIO_STATE, state.toString().toByteArray(Charsets.UTF_8))
    }

    fun stop() {
        stopRecording()?.let { msg ->
            android.os.Handler(android.os.Looper.getMainLooper()).post { Session.toast(msg) }
        }
        pcSound?.stop()
        pcSound = null
        running.set(false)
        try { socket?.close() } catch (ignored: Exception) {}
        writer?.interrupt()
        decoder.close()
    }

    fun sendTouch(action: Int, pointerId: Int, tool: Int, buttons: Int, x: Float, y: Float, pressure: Float) {
        send(Protocol.TOUCH, Protocol.touch(action, pointerId, tool, buttons, x, y, pressure))
    }

    fun sendMouse(kind: Int, button: Int, x: Float, y: Float, amount: Float) {
        send(Protocol.MOUSE, Protocol.mouse(kind, button, x, y, amount))
    }

    fun sendInk(kind: Int, color: Int = 0, width: Float = 0f, x: Float = 0f, y: Float = 0f) {
        send(Protocol.INK, Protocol.ink(kind, color, width, x, y))
    }

    fun sendCameraVideo(flags: Int, ptsUs: Long, data: ByteArray) {
        // Don't let camera video pile up behind a slow network: drop
        // non-key frames while the queue is long (the PC waits for the next keyframe).
        val key = (flags and (Protocol.VIDEO_FLAG_KEYFRAME or Protocol.VIDEO_FLAG_CONFIG)) != 0
        if (!key && (cameraSkipping || queue.size > 30)) {
            // Once a frame is dropped, the rest until the next keyframe would decode wrong.
            cameraSkipping = true
            return
        }
        if (key) cameraSkipping = false
        send(Protocol.CAMERA_VIDEO, CaptureProtocol.video(flags, ptsUs, data))
    }

    fun sendCameraState(state: JSONObject) = send(Protocol.CAMERA_STATE, state.toString().toByteArray(Charsets.UTF_8))

    fun sendMicAudio(ptsUs: Long, pcm: ByteArray) {
        if (queue.size > 60) return
        send(Protocol.MIC_AUDIO, CaptureProtocol.audio(ptsUs, pcm))
    }

    fun sendMicState(state: JSONObject) = send(Protocol.MIC_STATE, state.toString().toByteArray(Charsets.UTF_8))

    fun sendText(text: String) {
        if (text.isNotEmpty()) send(Protocol.TEXT, text.toByteArray(Charsets.UTF_8))
    }

    fun sendCombo(action: Int, mods: Int, key: Int) {
        send(Protocol.KEY_COMBO, Protocol.combo(action, mods, key))
    }

    /** A shortcut such as Ctrl+C: `sendShortcut(MOD_CTRL, 'C'.code)`. */
    fun sendShortcut(mods: Int, key: Int) = sendCombo(Protocol.COMBO_TAP, mods, key)

    fun sendClipboard(text: String) {
        if (text.isNotEmpty() && text.length <= 1_000_000) send(Protocol.CLIPBOARD, text.toByteArray(Charsets.UTF_8))
    }

    fun selectDisplay(index: Int) = send(Protocol.SELECT_DISPLAY, byteArrayOf(index.toByte()))

    fun requestScreenshot() = send(Protocol.SCREENSHOT, ByteArray(0))

    /** Sends a file the user picked, on a background thread. */
    fun sendFile(uri: android.net.Uri, nameOverride: String? = null) {
        val id = synchronized(this) { ++nextFileId }
        Thread({
            val (described, knownSize) = try { describe(context, uri) } catch (e: Exception) { "file" to -1L }
            val name = nameOverride ?: described
            try {
                val cr = context.contentResolver
                // The PC needs the exact size up front.
                val size = if (knownSize >= 0) knownSize else cr.openInputStream(uri)!!.use { s ->
                    var n = 0L
                    val b = ByteArray(64 * 1024)
                    while (true) { val r = s.read(b); if (r < 0) break; n += r }
                    n
                }
                send(Protocol.FILE_OFFER, org.json.JSONObject()
                    .put("id", id).put("name", name).put("size", size).toString().toByteArray(Charsets.UTF_8))
                var sent = 0L
                cr.openInputStream(uri)!!.use { s ->
                    val buf = ByteArray(Protocol.FILE_CHUNK)
                    while (running.get()) {
                        val n = s.read(buf)
                        if (n < 0) break
                        // Don't let a big file fill memory; wait for the network.
                        while (queue.size > 8 && running.get()) Thread.sleep(5)
                        send(Protocol.FILE_DATA, ByteBuffer.allocate(4 + n).putInt(id).put(buf, 0, n).array())
                        sent += n
                    }
                }
                val ok = running.get() && sent == size
                send(Protocol.FILE_END, ByteBuffer.allocate(5).putInt(id).put((if (ok) 1 else 0).toByte()).array())
                listener.onFileSent(name, if (ok) null else "the connection ended")
            } catch (e: Exception) {
                Log.w(TAG, "sending $name", e)
                send(Protocol.FILE_END, ByteBuffer.allocate(5).putInt(id).put(0).array())
                listener.onFileSent(name, e.message ?: e.javaClass.simpleName)
            }
        }, "androscreen-file").start()
    }

    /** The device turned: its screen is now [w]x[h] (the PC turns the second screen too). */
    fun sendScreenSize(w: Int, h: Int) {
        send(Protocol.SCREEN_SIZE, java.nio.ByteBuffer.allocate(8).putInt(w).putInt(h).array())
    }

    fun sendKey(key: Int) {
        send(Protocol.KEY, byteArrayOf(key.toByte()))
    }

    private fun send(type: Int, payload: ByteArray) {
        if (!running.get()) return
        queue.offer(Protocol.Frame(type, payload))
    }

    /**
     * Sends queued messages. Everything waiting is merged where possible and
     * written with one flush, so a burst of input costs one network packet.
     */
    private fun writeLoop(o: DataOutputStream) {
        val batch = ArrayList<Protocol.Frame>()
        try {
            while (running.get()) {
                val first = queue.poll(500, java.util.concurrent.TimeUnit.MILLISECONDS) ?: continue
                batch.clear()
                batch.add(first)
                queue.drainTo(batch)
                synchronized(o) {
                    for (f in Protocol.coalesce(batch)) Protocol.write(o, f.type, f.payload)
                    o.flush()
                }
            }
        } catch (ignored: InterruptedException) {
        } catch (e: Exception) {
            if (running.get()) Log.w(TAG, "send failed", e)
            // The reader notices the broken connection and reports it.
            try { socket?.close() } catch (ignored: Exception) {}
        }
    }

    private fun run() {
        var error: Throwable? = null
        var streamed = false
        try {
            val raw = Socket()
            raw.tcpNoDelay = true
            // Use the Wi-Fi (or hotspot) network that reaches the PC, even when
            // Android prefers mobile data because that Wi-Fi has no internet.
            Networks.bindTo(context, host)?.bindSocket(raw)
            raw.connect(InetSocketAddress(host, port), CONNECT_TIMEOUT_MS)
            val s = Tls.wrap(raw, host, port)
            socket = s
            val fingerprint = Pairing.hex(Tls.peerFingerprint(s))
            if (expectedFingerprint != null && expectedFingerprint != fingerprint) {
                throw SetupException("The computer at $host isn't the PC from the QR code. Scan the code again.")
            }
            peerFingerprint = fingerprint
            val known = paired.get(fingerprint)
            hostName = known?.name
            val input = DataInputStream(BufferedInputStream(s.inputStream, 1 shl 16))
            val o = DataOutputStream(BufferedOutputStream(s.outputStream))
            out = o
            synchronized(o) {
                // A new pairing registers our hardware-held key with the PC.
                val deviceKey = if (known == null) DeviceKey.publicKeyHex() else null
                Protocol.write(o, Protocol.HELLO, Protocol.hello(helloInfo, known?.token, known == null, deviceKey))
                o.flush()
            }

            var first = Protocol.read(input) ?: throw java.io.EOFException("host closed the connection")
            if (first.type == Protocol.ERROR) throw HostClosedException(String(first.payload, Charsets.UTF_8))
            if (first.type == Protocol.AUTH_CHALLENGE && known != null) {
                // Prove we are the tablet that paired, with the key that never leaves it.
                val fpBytes = fingerprint.chunked(2).map { it.toInt(16).toByte() }.toByteArray()
                val signature = DeviceKey.sign(DeviceKey.authMessage(fpBytes, first.payload))
                    ?: throw SetupException("This tablet's security key is gone. Remove it on the PC and pair again.")
                synchronized(o) {
                    Protocol.write(o, Protocol.AUTH_PROOF, signature)
                    o.flush()
                }
                first = Protocol.read(input) ?: throw java.io.EOFException("host closed the connection")
                if (first.type == Protocol.ERROR) throw HostClosedException(String(first.payload, Charsets.UTF_8))
            }
            if (first.type == Protocol.PAIR_COMMIT) {
                pair(input, o, first.payload.copyOf(32), fingerprint,
                    needsPassword = first.payload.size == 33 && (first.payload[32].toInt() and 1) == 1)
                first = Protocol.read(input) ?: throw java.io.EOFException("host closed the connection")
            } else if (known == null) {
                // An unknown PC must pair; skipping it would let an impostor in.
                throw SetupException("this PC skipped pairing; refusing to connect")
            }
            if (first.type == Protocol.ERROR) throw HostClosedException(String(first.payload, Charsets.UTF_8))
            if (first.type != Protocol.STREAM_CONFIG) throw java.io.IOException("expected stream config, got ${first.type}")
            writer = Thread({ writeLoop(o) }, "androscreen-writer").also { it.start() }
            streamConfig(first.payload)
            streamed = true
            startPinger()

            while (running.get()) {
                val frame = Protocol.read(input) ?: break
                lastHeard = System.currentTimeMillis()
                when (frame.type) {
                    Protocol.VIDEO -> {
                        val p = Protocol.parseVideo(frame.payload)
                        if (p.isConfig) lastConfig = p
                        recorder?.video(p)
                        decoder.queue(p)
                    }
                    Protocol.STREAM_CONFIG -> streamConfig(frame.payload)
                    Protocol.ERROR -> throw HostClosedException(String(frame.payload, Charsets.UTF_8))
                    Protocol.CLIPBOARD -> listener.onClipboard(String(frame.payload, Charsets.UTF_8))
                    Protocol.DISPLAYS -> {
                        val o = JSONObject(String(frame.payload, Charsets.UTF_8))
                        val arr = o.getJSONArray("names")
                        listener.onDisplays(List(arr.length()) { arr.getString(it) }, o.optInt("current", 0))
                    }
                    Protocol.NOTICE -> listener.onNotice(String(frame.payload, Charsets.UTF_8))
                    Protocol.PC_LOCKED -> {
                        val b = frame.payload.firstOrNull()?.toInt() ?: 0
                        listener.onPcLocked(b and 1 != 0, b and 2 != 0)
                    }
                    Protocol.UNLOCK_CHALLENGE -> {
                        // Only sign right after the user asked: nothing on the PC
                        // can make this tablet unlock it by itself.
                        val asked = android.os.SystemClock.elapsedRealtime() - unlockAskedAt
                        if (frame.payload.size == 32 && unlockAskedAt > 0 && asked < 60_000) {
                            unlockAskedAt = 0
                            DeviceKey.sign(DeviceKey.unlockMessage(frame.payload))?.let {
                                send(Protocol.UNLOCK_PROOF, it)
                            }
                        }
                    }
                    Protocol.WAKE_INFO -> {
                        val o = JSONObject(String(frame.payload, Charsets.UTF_8))
                        val a = o.optJSONArray("macs")
                        val macs = List(a?.length() ?: 0) { a!!.getString(it) }.filter { Wake.parseMac(it) != null }
                        peerFingerprint?.let { fp ->
                            val settings = Settings(context)
                            if (macs.isNotEmpty()) settings.setWakeMacs(fp, macs)
                            // Remember (or forget) the PC's relay for when nothing else reaches it.
                            settings.setRelay(fp, o.optString("relay", ""))
                        }
                    }
                    Protocol.PC_AUDIO_CONFIG -> {
                        val o = JSONObject(String(frame.payload, Charsets.UTF_8))
                        val a = o.optJSONArray("asc")
                        val asc = ByteArray(a?.length() ?: 0) { a!!.getInt(it).toByte() }
                        pcSound?.stop()
                        audioConfig = if (asc.isNotEmpty()) {
                            Recorder.AudioConfig(o.optInt("sample_rate", 48000), o.optInt("channels", 2), asc)
                        } else null
                        pcSound = if (o.optString("codec") == "aac" && asc.isNotEmpty()) {
                            PcSoundPlayer(o.optInt("sample_rate", 48000), o.optInt("channels", 2), asc)
                        } else null
                    }
                    Protocol.PC_AUDIO -> if (frame.payload.size > 8) {
                        val data = frame.payload.copyOfRange(8, frame.payload.size)
                        pcSound?.frame(data)
                        recorder?.audio(Protocol.readU64(frame.payload), data)
                    }
                    Protocol.APP_CONTEXT -> {
                        val o = JSONObject(String(frame.payload, Charsets.UTF_8))
                        listener.onAppContext(AppTools.Context(o.optString("exe"), o.optString("name"),
                            o.optString("kind", "other"), o.optBoolean("slideshow")))
                    }
                    Protocol.OPEN_FILE_LINK -> listener.onFileLinkWanted()
                    Protocol.FILE_OFFER -> incoming.offer(frame.payload)
                    Protocol.FILE_DATA -> incoming.data(frame.payload)
                    Protocol.FILE_END -> incoming.end(frame.payload)?.let { listener.onFileReceived(it) }
                    Protocol.PING -> send(Protocol.PONG, frame.payload)
                    Protocol.PONG -> {
                        val sentNs = Protocol.readU64(frame.payload)
                        listener.onRoundTrip((System.nanoTime() - sentNs) / 1_000_000)
                    }
                    else -> Log.d(TAG, "ignoring message type ${frame.type}")
                }
            }
        } catch (e: Throwable) {
            if (running.get()) {
                error = e
                Log.w(TAG, "connection ended", e)
            }
        } finally {
            running.set(false)
            try { socket?.close() } catch (ignored: Exception) {}
            decoder.close()
            writer?.interrupt()
            incoming.close()
            listener.onDisconnected(error, streamed)
        }
    }

    private fun streamConfig(payload: ByteArray) {
        val cfg = JSONObject(String(payload, Charsets.UTF_8))
        val version = cfg.getInt("protocol_version")
        if (version != Protocol.VERSION) {
            throw SetupException("The PC app speaks protocol v$version and this app speaks v${Protocol.VERSION}. Update both to the same release.")
        }
        val width = cfg.getInt("width")
        val height = cfg.getInt("height")
        // A new picture size can't continue the same file.
        if (recorder != null && videoSize != (width to height)) {
            stopRecording()?.let { msg ->
                android.os.Handler(android.os.Looper.getMainLooper()).post { Session.toast(msg) }
            }
        }
        videoSize = width to height
        decoder.configure(width, height)
        listener.onStreamConfig(width, height)
    }

    private fun pair(
        input: DataInputStream,
        o: DataOutputStream,
        commitment: ByteArray,
        fingerprint: String,
        needsPassword: Boolean,
    ) {
        val phoneNonce = Pairing.nonce()
        synchronized(o) {
            Protocol.write(o, Protocol.PAIR_NONCE, phoneNonce)
            o.flush()
        }
        val reveal = Protocol.read(input) ?: throw java.io.EOFException("PC closed the connection")
        if (reveal.type != Protocol.PAIR_REVEAL) throw java.io.IOException("unexpected pairing message ${reveal.type}")
        if (!Pairing.sha256(reveal.payload).contentEquals(commitment)) {
            throw SetupException("Pairing check failed. Someone may be interfering with the connection.")
        }
        val fpBytes = fingerprint.chunked(2).map { it.toInt(16).toByte() }.toByteArray()
        val code = Pairing.format(Pairing.code(fpBytes, reveal.payload, phoneNonce))
        val previous = paired.fingerprintAt(host)
        // Always show the code, even after a QR scan. The QR code proves to
        // the phone that it reached the right PC, but the PC can only tell
        // this phone from another device on the network asking at the same
        // moment if the person compares the codes; without a code on the
        // phone they would accept the PC's prompt blindly.
        val answer = listener.confirmPairing(code, previous != null && previous != fingerprint, needsPassword)
        val ok = answer != null
        val confirm = if (ok && needsPassword) {
            // Proves we know the password without sending it (see Pairing.passwordProof).
            byteArrayOf(1) + Pairing.passwordProof(answer!!, fpBytes, reveal.payload, phoneNonce)
        } else {
            byteArrayOf(if (ok) 1 else 0)
        }
        synchronized(o) {
            Protocol.write(o, Protocol.PAIR_CONFIRM, confirm)
            o.flush()
        }
        val result = Protocol.read(input) ?: throw java.io.EOFException("PC closed the connection")
        if (result.type == Protocol.ERROR) {
            val reason = String(result.payload, Charsets.UTF_8)
            throw if (ok) SetupException(reason) else SetupException("Pairing cancelled.")
        }
        if (result.type != Protocol.PAIR_RESULT) throw java.io.IOException("unexpected pairing message ${result.type}")
        val r = JSONObject(String(result.payload, Charsets.UTF_8))
        if (!ok) throw SetupException("Pairing cancelled.")
        if (!r.getBoolean("accepted")) throw SetupException("The PC declined pairing.")
        val name = r.optString("host_name", host)
        paired.put(PairedHosts.Host(fingerprint, name, r.getString("token"), host))
        hostName = name
        listener.onPaired(name)
    }

    /** When the PC was last heard from (it answers every ping). */
    @Volatile private var lastHeard = System.currentTimeMillis()

    private fun startPinger() {
        lastHeard = System.currentTimeMillis()
        Thread({
            while (running.get()) {
                // Nothing from the PC for a while (the tablet changed networks,
                // or the link died without a reset): close the socket so the
                // session reconnects right away instead of freezing.
                if (System.currentTimeMillis() - lastHeard > SILENCE_MS) {
                    Log.i(TAG, "nothing from the PC for ${SILENCE_MS / 1000} s; reconnecting")
                    try { socket?.close() } catch (ignored: Exception) {}
                    break
                }
                send(Protocol.PING, Protocol.u64(System.nanoTime()))
                try { Thread.sleep(PING_INTERVAL_MS) } catch (ignored: InterruptedException) { break }
            }
        }, "androscreen-ping").start()
    }

    companion object {
        private const val TAG = "AndroScreen"
        private const val CONNECT_TIMEOUT_MS = 5000
        private const val PING_INTERVAL_MS = 2000L
        private const val SILENCE_MS = 7000L
    }
}
