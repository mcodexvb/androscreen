package dev.androscreen.client

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.util.Log
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * Plays the PC's sound: AAC frames from the PC, decoded by the tablet's
 * codec and played with a short buffer. If frames pile up (the tablet was
 * busy), the oldest are dropped so the sound stays close to the picture.
 */
class PcSoundPlayer(private val rate: Int, private val channels: Int, private val asc: ByteArray) {
    private val queue = LinkedBlockingQueue<ByteArray>()
    @Volatile private var running = true
    private val thread = Thread({ run() }, "pc-sound").also { it.start() }

    fun frame(data: ByteArray) {
        if (!running) return
        queue.offer(data)
        // Far behind (the phone was busy): skip back to a short buffer, once,
        // instead of clipping a frame here and there (that crackles).
        if (queue.size > MAX_QUEUED) while (queue.size > PREFILL) queue.poll()
    }

    fun stop() {
        running = false
        thread.interrupt()
    }

    private fun run() {
        var codec: MediaCodec? = null
        var track: AudioTrack? = null
        try {
            val format = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, rate, channels)
            format.setByteBuffer("csd-0", java.nio.ByteBuffer.wrap(asc))
            format.setInteger(MediaFormat.KEY_IS_ADTS, 0)
            codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
            codec.configure(format, null, null, 0)
            codec.start()
            track = newTrack(rate, channels)
            track.play()
            val info = MediaCodec.BufferInfo()
            var pts = 0L
            var pcm = ByteArray(0)
            // A small cushion against Wi-Fi jitter: wait for a few frames
            // before playing, and again after running dry.
            var waiting = true
            while (running) {
                if (waiting) {
                    if (queue.size < PREFILL) { Thread.sleep(10); continue }
                    waiting = false
                }
                val data = queue.poll(200, TimeUnit.MILLISECONDS)
                if (data == null) { waiting = true; continue }
                val inIndex = codec.dequeueInputBuffer(20_000)
                if (inIndex >= 0) {
                    val buf = codec.getInputBuffer(inIndex)!!
                    buf.clear()
                    buf.put(data, 0, minOf(data.size, buf.remaining()))
                    codec.queueInputBuffer(inIndex, 0, minOf(data.size, buf.capacity()), pts, 0)
                    pts += 1024L * 1_000_000 / rate
                }
                while (running) {
                    val outIndex = codec.dequeueOutputBuffer(info, 0)
                    if (outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        val f = codec.outputFormat
                        val r = f.getInteger(MediaFormat.KEY_SAMPLE_RATE)
                        val c = f.getInteger(MediaFormat.KEY_CHANNEL_COUNT)
                        track?.release()
                        track = newTrack(r, c).also { it.play() }
                        continue
                    }
                    if (outIndex < 0) break
                    val out = codec.getOutputBuffer(outIndex)!!
                    if (pcm.size < info.size) pcm = ByteArray(info.size)
                    out.position(info.offset)
                    out.get(pcm, 0, info.size)
                    codec.releaseOutputBuffer(outIndex, false)
                    track?.write(pcm, 0, info.size)
                }
            }
        } catch (e: InterruptedException) {
            // stopped
        } catch (e: Exception) {
            Log.w("AndroScreen", "PC sound: $e")
            val msg = "The PC's sound can't be played here: ${e.message ?: e.javaClass.simpleName}"
            android.os.Handler(android.os.Looper.getMainLooper()).post { Session.toast(msg) }
        } finally {
            try { codec?.stop() } catch (ignored: Exception) {}
            try { codec?.release() } catch (ignored: Exception) {}
            try { track?.stop() } catch (ignored: Exception) {}
            try { track?.release() } catch (ignored: Exception) {}
        }
    }

    private fun newTrack(rate: Int, channels: Int): AudioTrack {
        val mask = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val min = AudioTrack.getMinBufferSize(rate, mask, AudioFormat.ENCODING_PCM_16BIT)
        return AudioTrack.Builder()
            .setAudioAttributes(AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                .build())
            .setAudioFormat(AudioFormat.Builder()
                .setSampleRate(rate)
                .setChannelMask(mask)
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .build())
            .setBufferSizeInBytes(maxOf(min * 4, rate * channels * 2 / 4))
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()
    }

    companion object {
        /** About 1 s of AAC frames (1024 samples each). */
        private const val MAX_QUEUED = 45
        /** About 130 ms. */
        private const val PREFILL = 6
    }
}
