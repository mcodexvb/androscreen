package dev.androscreen.client

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface

/**
 * H.264 decoder that can lose its output surface (app minimized, rotated,
 * moved into picture-in-picture) and change size mid-stream without the
 * connection dropping.
 *
 * Packets that arrive while there is no surface are dropped. Whenever a new
 * decoder starts it waits for the next codec-config packet (the host sends
 * SPS/PPS with every keyframe) and [onNeedKeyframe] asks the host for one.
 */
class VideoDecoder(
    private val onNeedKeyframe: () -> Unit,
    /** true: nothing to show video on (minimized), so the PC can stop sending it. */
    private val onPause: (Boolean) -> Unit,
) {
    private val lock = Object()
    private var surface: Surface? = null
    private var width = 0
    private var height = 0
    private var codec: MediaCodec? = null
    private var waitingForConfig = true
    @Volatile private var closed = false

    /** The host announced a (new) video size. */
    fun configure(w: Int, h: Int) = synchronized(lock) {
        width = w
        height = h
        restart()
        if (surface == null) onPause(true)
    }

    fun attach(s: Surface) = synchronized(lock) {
        if (s === surface && codec != null) return
        val wasHidden = surface == null
        surface = s
        restart()
        if (wasHidden) onPause(false)
    }

    fun detach() = synchronized(lock) {
        if (surface == null) return
        surface = null
        release()
        onPause(true)
    }

    fun close() = synchronized(lock) {
        closed = true
        surface = null
        release()
    }

    fun queue(pkt: Protocol.VideoPacket) = synchronized(lock) {
        val c = codec ?: return
        if (waitingForConfig) {
            if (!pkt.isConfig) return
            waitingForConfig = false
        }
        try {
            var index: Int
            var tries = 0
            do {
                index = c.dequeueInputBuffer(INPUT_TIMEOUT_US)
                // Don't hold the lock forever if the decoder is stuck.
                if (++tries > 50) return
            } while (index < 0)
            val buf = c.getInputBuffer(index) ?: return
            buf.clear()
            buf.put(pkt.data, pkt.offset, pkt.size)
            val flags = if (pkt.isConfig) MediaCodec.BUFFER_FLAG_CODEC_CONFIG else 0
            c.queueInputBuffer(index, 0, pkt.size, pkt.ptsUs, flags)
        } catch (e: IllegalStateException) {
            Log.w(TAG, "decoder failed; restarting", e)
            restart()
        }
    }

    private fun restart() {
        release()
        val s = surface ?: return
        if (closed || width <= 0 || height <= 0 || !s.isValid) return
        try {
            val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            // Some vendor decoders buffer less when told the stream is real-time.
            format.setInteger(MediaFormat.KEY_PRIORITY, 0)
            val c = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            c.configure(format, s, null, 0)
            c.start()
            codec = c
            waitingForConfig = true
            Thread({ drain(c) }, "androscreen-decoder").start()
            onNeedKeyframe()
        } catch (e: Exception) {
            Log.w(TAG, "could not start the decoder", e)
            codec = null
        }
    }

    private fun release() {
        val c = codec ?: return
        codec = null
        try { c.stop() } catch (ignored: Exception) {}
        try { c.release() } catch (ignored: Exception) {}
    }

    private fun drain(c: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        try {
            while (!closed && codec === c) {
                val index = c.dequeueOutputBuffer(info, OUTPUT_TIMEOUT_US)
                // Render immediately: we want the newest frame, not smooth pacing.
                if (index >= 0) c.releaseOutputBuffer(index, true)
            }
        } catch (e: IllegalStateException) {
            // Released while we were waiting; normal when the surface goes away.
        }
    }

    companion object {
        private const val TAG = "AndroScreen"
        private const val INPUT_TIMEOUT_US = 10_000L
        private const val OUTPUT_TIMEOUT_US = 10_000L
    }
}
