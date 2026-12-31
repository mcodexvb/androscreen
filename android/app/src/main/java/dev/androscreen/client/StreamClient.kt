package dev.androscreen.client

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Connects to the PC host, decodes the H.264 stream onto [surface] and sends
 * touch events back. All callbacks arrive on background threads.
 */
class StreamClient(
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
        /** The host told us the video size; size the surface to match. */
        fun onStreamConfig(width: Int, height: Int)
        /** The decoder needs an output surface now. Called after onStreamConfig. */
        fun awaitSurface(): Surface?
        fun onRoundTrip(ms: Long)
        fun onDisconnected(error: Throwable?)
    }

    private val running = AtomicBoolean(false)
    private var socket: java.net.Socket? = null
    private var out: DataOutputStream? = null
    private val sender = Executors.newSingleThreadExecutor()
    private var codec: MediaCodec? = null

    fun start() {
        running.set(true)
        Thread({ run() }, "androscreen-reader").start()
    }

    fun stop() {
        running.set(false)
        try { socket?.close() } catch (ignored: Exception) {}
        sender.shutdownNow()
    }

    fun sendTouch(action: Int, pointerId: Int, tool: Int, buttons: Int, x: Float, y: Float, pressure: Float) {
        send(Protocol.TOUCH, Protocol.touch(action, pointerId, tool, buttons, x, y, pressure))
    }

    private fun send(type: Int, payload: ByteArray) {
        val o = out ?: return
        if (!running.get()) return
        try {
            sender.execute {
                try {
                    synchronized(o) {
                        Protocol.write(o, type, payload)
                        o.flush()
                    }
                } catch (e: Exception) {
                    Log.w(TAG, "send failed", e)
                }
            }
        } catch (ignored: java.util.concurrent.RejectedExecutionException) {
            // Already stopped.
        }
    }

    private fun run() {
        var error: Throwable? = null
        try {
            val raw = Socket()
            raw.tcpNoDelay = true
            raw.connect(InetSocketAddress(host, port), CONNECT_TIMEOUT_MS)
            val s = Tls.wrap(raw, host, port)
            socket = s
            val fingerprint = Pairing.hex(Tls.peerFingerprint(s))
            val known = paired.get(fingerprint)
            val input = DataInputStream(BufferedInputStream(s.inputStream, 1 shl 16))
            val o = DataOutputStream(BufferedOutputStream(s.outputStream))
            out = o
            synchronized(o) {
                Protocol.write(o, Protocol.HELLO, Protocol.hello(helloInfo, known?.token, known == null))
                o.flush()
            }

            var first = Protocol.read(input) ?: throw java.io.EOFException("host closed the connection")
            if (first.type == Protocol.PAIR_COMMIT) {
                pair(input, o, first.payload, fingerprint)
                first = Protocol.read(input) ?: throw java.io.EOFException("host closed the connection")
            } else if (known == null) {
                // An unknown PC must pair; skipping it would let an impostor in.
                throw java.io.IOException("this PC skipped pairing; refusing to connect")
            }
            if (first.type != Protocol.STREAM_CONFIG) throw java.io.IOException("expected stream config, got ${first.type}")
            val cfg = JSONObject(String(first.payload, Charsets.UTF_8))
            val version = cfg.getInt("protocol_version")
            if (version != Protocol.VERSION) {
                throw java.io.IOException("PC app speaks protocol v$version, this app speaks v${Protocol.VERSION}; update both")
            }
            val width = cfg.getInt("width")
            val height = cfg.getInt("height")
            listener.onStreamConfig(width, height)
            val surface = listener.awaitSurface() ?: throw java.io.IOException("no surface to draw on")

            val c = createDecoder(width, height, surface)
            codec = c
            val drainer = Thread({ drain(c) }, "androscreen-decoder")
            drainer.start()
            startPinger()

            while (running.get()) {
                val frame = Protocol.read(input) ?: break
                when (frame.type) {
                    Protocol.VIDEO -> queue(c, Protocol.parseVideo(frame.payload))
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
            codec?.let {
                try { it.stop() } catch (ignored: Exception) {}
                it.release()
            }
            codec = null
            sender.shutdownNow()
            listener.onDisconnected(error)
        }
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
            throw java.io.IOException("pairing check failed; someone may be interfering with the connection")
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
        if (!ok) throw java.io.IOException("pairing cancelled")
        if (!r.getBoolean("accepted")) throw java.io.IOException("the PC declined pairing")
        val hostName = r.optString("host_name", host)
        paired.put(PairedHosts.Host(fingerprint, hostName, r.getString("token"), host))
        listener.onPaired(hostName)
    }

    private fun createDecoder(width: Int, height: Int, surface: Surface): MediaCodec {
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        // Some vendor decoders buffer less when told the stream is real-time.
        format.setInteger(MediaFormat.KEY_PRIORITY, 0)
        val c = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        c.configure(format, surface, null, 0)
        c.start()
        return c
    }

    private fun queue(c: MediaCodec, pkt: Protocol.VideoPacket) {
        var index: Int
        do {
            index = c.dequeueInputBuffer(INPUT_TIMEOUT_US)
            if (!running.get()) return
        } while (index < 0)
        val buf = c.getInputBuffer(index) ?: return
        buf.clear()
        buf.put(pkt.data, pkt.offset, pkt.size)
        val flags = if (pkt.isConfig) MediaCodec.BUFFER_FLAG_CODEC_CONFIG else 0
        c.queueInputBuffer(index, 0, pkt.size, pkt.ptsUs, flags)
    }

    private fun drain(c: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        try {
            while (running.get()) {
                val index = c.dequeueOutputBuffer(info, OUTPUT_TIMEOUT_US)
                if (index >= 0) {
                    // Render immediately: we want the newest frame, not smooth pacing.
                    c.releaseOutputBuffer(index, true)
                }
            }
        } catch (e: IllegalStateException) {
            // Codec was released while we were waiting; normal on disconnect.
        }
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
        private const val INPUT_TIMEOUT_US = 10_000L
        private const val OUTPUT_TIMEOUT_US = 10_000L
        private const val PING_INTERVAL_MS = 2000L
    }
}
