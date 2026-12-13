package dev.androscreen.client

import android.util.Log
import org.json.JSONObject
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
) {
    interface Listener {
        /**
         * First connection to this PC: show [code] and return true only if the
         * user confirms the PC shows the same code. Blocks until answered.
         * [identityChanged] means a different PC used to answer at this address.
         */
        fun confirmPairing(code: String, identityChanged: Boolean): Boolean
        fun onPaired(hostName: String)
        /** The host told us the video size (at the start, and again if the PC's screen changes). */
        fun onStreamConfig(width: Int, height: Int)
        fun onRoundTrip(ms: Long)
        /** [streamed] is true if video had started, i.e. this was a working session that dropped. */
        fun onDisconnected(error: Throwable?, streamed: Boolean)
    }

    val decoder = VideoDecoder(
        onNeedKeyframe = { send(Protocol.REQUEST_KEYFRAME, ByteArray(0)) },
        onPause = { send(Protocol.VIDEO_PAUSE, byteArrayOf(if (it) 1 else 0)) },
    )
    val address: String get() = host
    val portNumber: Int get() = port
    /** The PC's name once known (paired PCs, or after pairing). */
    @Volatile var hostName: String? = null
        private set

    private val running = AtomicBoolean(false)
    private var socket: java.net.Socket? = null
    private var out: DataOutputStream? = null
    private val queue = java.util.concurrent.LinkedBlockingQueue<Protocol.Frame>()
    private var writer: Thread? = null

    fun start() {
        running.set(true)
        Thread({ run() }, "androscreen-reader").start()
    }

    fun stop() {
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

    fun sendText(text: String) {
        if (text.isNotEmpty()) send(Protocol.TEXT, text.toByteArray(Charsets.UTF_8))
    }

    fun sendCombo(action: Int, mods: Int, key: Int) {
        send(Protocol.KEY_COMBO, Protocol.combo(action, mods, key))
    }

    /** A shortcut such as Ctrl+C: `sendShortcut(MOD_CTRL, 'C'.code)`. */
    fun sendShortcut(mods: Int, key: Int) = sendCombo(Protocol.COMBO_TAP, mods, key)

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
            val known = paired.get(fingerprint)
            hostName = known?.name
            val input = DataInputStream(BufferedInputStream(s.inputStream, 1 shl 16))
            val o = DataOutputStream(BufferedOutputStream(s.outputStream))
            out = o
            synchronized(o) {
                Protocol.write(o, Protocol.HELLO, Protocol.hello(helloInfo, known?.token, known == null))
                o.flush()
            }

            var first = Protocol.read(input) ?: throw java.io.EOFException("host closed the connection")
            if (first.type == Protocol.ERROR) throw HostClosedException(String(first.payload, Charsets.UTF_8))
            if (first.type == Protocol.PAIR_COMMIT) {
                pair(input, o, first.payload, fingerprint)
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
                when (frame.type) {
                    Protocol.VIDEO -> decoder.queue(Protocol.parseVideo(frame.payload))
                    Protocol.STREAM_CONFIG -> streamConfig(frame.payload)
                    Protocol.ERROR -> throw HostClosedException(String(frame.payload, Charsets.UTF_8))
                    Protocol.PING -> send(Protocol.PONG, frame.payload)
                    Protocol.PONG -> {
                        val sentNs = Protocol.readU64(frame.payload)
                        listener.onRoundTrip((System.nanoTime() - sentNs) / 1_000_000)
                    }
                    else -> Log.d(TAG, "ignoring message type ${frame.type}")
                }
            }
        } catch (e: Throwable) {
            if (running.get()) error = e
        } finally {
            running.set(false)
            try { socket?.close() } catch (ignored: Exception) {}
            decoder.close()
            writer?.interrupt()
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
        decoder.configure(width, height)
        listener.onStreamConfig(width, height)
    }

    private fun pair(input: DataInputStream, o: DataOutputStream, commitment: ByteArray, fingerprint: String) {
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
        val ok = listener.confirmPairing(code, previous != null && previous != fingerprint)
        synchronized(o) {
            Protocol.write(o, Protocol.PAIR_CONFIRM, byteArrayOf(if (ok) 1 else 0))
            o.flush()
        }
        val result = Protocol.read(input) ?: throw java.io.EOFException("PC closed the connection")
        if (result.type != Protocol.PAIR_RESULT) throw java.io.IOException("unexpected pairing message ${result.type}")
        val r = JSONObject(String(result.payload, Charsets.UTF_8))
        if (!ok) throw SetupException("Pairing cancelled.")
        if (!r.getBoolean("accepted")) throw SetupException("The PC declined pairing.")
        val name = r.optString("host_name", host)
        paired.put(PairedHosts.Host(fingerprint, name, r.getString("token"), host))
        hostName = name
        listener.onPaired(name)
    }

    private fun startPinger() {
        Thread({
            while (running.get()) {
                send(Protocol.PING, Protocol.u64(System.nanoTime()))
                try { Thread.sleep(PING_INTERVAL_MS) } catch (ignored: InterruptedException) { break }
            }
        }, "androscreen-ping").start()
    }

    companion object {
        private const val TAG = "AndroScreen"
        private const val CONNECT_TIMEOUT_MS = 5000
        private const val PING_INTERVAL_MS = 2000L
    }
}
