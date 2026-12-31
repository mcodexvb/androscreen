package dev.androscreen.client

import android.content.ContentValues
import android.content.Context
import android.media.MediaCodec
import android.media.MediaFormat
import android.media.MediaMuxer
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.MediaStore
import android.util.Log
import java.nio.ByteBuffer
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Records the session to an MP4 in Movies/AndroScreen, on the tablet. It
 * stores the H.264 the PC already sends (no re-encoding, no extra data on
 * the network) and the PC's sound when that is on.
 */
class Recorder(
    private val context: Context,
    private val width: Int,
    private val height: Int,
    private val audio: AudioConfig?,
) {
    class AudioConfig(val rate: Int, val channels: Int, val asc: ByteArray)

    private var sps: ByteArray? = null
    private var pps: ByteArray? = null
    private var muxer: MediaMuxer? = null
    private var fd: ParcelFileDescriptor? = null
    private var uri: Uri? = null
    private var videoTrack = -1
    private var audioTrack = -1
    private var basePts = -1L
    private var lastVideoPts = -1L
    private var lastAudioPts = -1L
    val name: String = "AndroScreen ${SimpleDateFormat("yyyy-MM-dd HH.mm.ss", Locale.US).format(Date())}.mp4"
    @Volatile var failed: String? = null
        private set

    private val info = MediaCodec.BufferInfo()

    @Synchronized
    fun video(p: Protocol.VideoPacket) {
        if (failed != null) return
        try {
            if (p.isConfig) {
                for (nal in nals(p.data, p.offset)) {
                    when (nal[4].toInt() and 0x1f) {
                        7 -> sps = nal
                        8 -> pps = nal
                    }
                }
                return
            }
            val key = (p.flags and Protocol.VIDEO_FLAG_KEYFRAME) != 0
            if (muxer == null) {
                // Start on a keyframe, once the parameter sets are known.
                if (!key || sps == null || pps == null) return
                open()
            }
            if (p.ptsUs <= lastVideoPts) return
            lastVideoPts = p.ptsUs
            if (basePts < 0) basePts = p.ptsUs
            info.set(0, p.size, p.ptsUs - basePts, if (key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
            muxer!!.writeSampleData(videoTrack, ByteBuffer.wrap(p.data, p.offset, p.size).slice(), info)
        } catch (e: Exception) {
            fail(e)
        }
    }

    @Synchronized
    fun audio(ptsUs: Long, data: ByteArray) {
        if (failed != null || audioTrack < 0 || basePts < 0) return
        try {
            // The PC stamps its sound from another clock: line the first
            // packet up with the video recorded so far.
            if (audioOffset == Long.MIN_VALUE) audioOffset = ptsUs - (lastVideoPts - basePts)
            val t = ptsUs - audioOffset
            if (t < 0 || t <= lastAudioPts) return
            lastAudioPts = t
            info.set(0, data.size, t, 0)
            muxer!!.writeSampleData(audioTrack, ByteBuffer.wrap(data), info)
        } catch (e: Exception) {
            fail(e)
        }
    }

    private var audioOffset = Long.MIN_VALUE

    /** Ends the file. Returns where it was saved, or null if nothing was recorded. */
    @Synchronized
    fun finish(): String? {
        val m = muxer
        muxer = null
        var ok = false
        try {
            if (m != null && lastVideoPts >= 0) {
                m.stop()
                ok = true
            }
        } catch (e: Exception) {
            Log.w(TAG, "recording: $e")
        } finally {
            try { m?.release() } catch (ignored: Exception) {}
            try { fd?.close() } catch (ignored: Exception) {}
        }
        val u = uri ?: return null
        return if (ok) {
            val v = ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }
            context.contentResolver.update(u, v, null, null)
            "Movies/AndroScreen/$name"
        } else {
            context.contentResolver.delete(u, null, null)
            null
        }
    }

    private fun open() {
        val values = ContentValues().apply {
            put(MediaStore.Video.Media.DISPLAY_NAME, name)
            put(MediaStore.Video.Media.MIME_TYPE, "video/mp4")
            put(MediaStore.Video.Media.RELATIVE_PATH, "Movies/AndroScreen")
            put(MediaStore.Video.Media.IS_PENDING, 1)
        }
        val u = context.contentResolver.insert(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, values)
            ?: throw IllegalStateException("can't create the video file")
        uri = u
        val f = context.contentResolver.openFileDescriptor(u, "rw")
            ?: throw IllegalStateException("can't open the video file")
        fd = f
        val m = MediaMuxer(f.fileDescriptor, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
        val v = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height)
        v.setByteBuffer("csd-0", ByteBuffer.wrap(sps!!))
        v.setByteBuffer("csd-1", ByteBuffer.wrap(pps!!))
        videoTrack = m.addTrack(v)
        if (audio != null) {
            val a = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, audio.rate, audio.channels)
            a.setByteBuffer("csd-0", ByteBuffer.wrap(audio.asc))
            audioTrack = m.addTrack(a)
        }
        m.start()
        muxer = m
    }

    private fun fail(e: Exception) {
        Log.w(TAG, "recording failed: $e")
        failed = e.message ?: e.javaClass.simpleName
    }

    companion object {
        private const val TAG = "AndroScreen"

        /** Annex-B NAL units, each with its 4-byte start code. */
        fun nals(data: ByteArray, from: Int): List<ByteArray> {
            val starts = mutableListOf<Int>()
            var i = from
            while (i + 3 < data.size) {
                if (data[i].toInt() == 0 && data[i + 1].toInt() == 0) {
                    if (data[i + 2].toInt() == 1) { starts += i; i += 3; continue }
                    if (data[i + 2].toInt() == 0 && data[i + 3].toInt() == 1) { starts += i; i += 4; continue }
                }
                i++
            }
            return starts.mapIndexed { k, s ->
                val end = if (k + 1 < starts.size) starts[k + 1] else data.size
                val body = data.copyOfRange(s + if (data[s + 2].toInt() == 1) 3 else 4, end)
                byteArrayOf(0, 0, 0, 1) + body
            }.filter { it.size > 4 }
        }
    }
}
