package dev.androscreen.client

import android.annotation.SuppressLint
import android.content.Context
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.display.DisplayManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaRecorder
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.util.Range
import android.util.Size
import android.view.Display
import android.view.Surface
import org.json.JSONObject
import java.nio.ByteBuffer

/**
 * Sends the tablet's camera and microphone to the PC.
 *
 * Each runs on its own thread, and every failure (permission taken away,
 * camera busy or disconnected, encoder error) only stops that stream and is
 * reported through [onError]; it never touches the screen session.
 */
class CameraStreamer(
    private val context: Context,
    private val client: StreamClient,
    private val front: Boolean,
    private val onError: (String) -> Unit,
) {
    private var thread: HandlerThread? = null
    private var handler: Handler? = null
    private var camera: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var codec: MediaCodec? = null
    private var input: Surface? = null
    @Volatile private var running = false
    private var sensor = 0
    private var size: Size? = null
    private var sentRotation = -1

    @SuppressLint("MissingPermission") // Checked by the caller before start().
    fun start() {
        running = true
        val t = HandlerThread("androscreen-camera").also { it.start() }
        thread = t
        val h = Handler(t.looper)
        handler = h
        h.post {
            try {
                open()
            } catch (e: Exception) {
                fail("Could not start the camera: ${e.message ?: e.javaClass.simpleName}")
            }
        }
    }

    @SuppressLint("MissingPermission")
    private fun open() {
        val cm = context.getSystemService(CameraManager::class.java) ?: throw IllegalStateException("no camera service")
        val wanted = if (front) CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK
        val id = cm.cameraIdList.firstOrNull {
            cm.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) == wanted
        } ?: cm.cameraIdList.firstOrNull() ?: throw IllegalStateException("this tablet has no camera")
        val chars = cm.getCameraCharacteristics(id)
        val sizes = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            ?.getOutputSizes(MediaCodec::class.java).orEmpty().toList()
        val size = pickSize(sizes)
        sensor = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
        this.size = size

        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, size.width, size.height).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, BITRATE)
            setInteger(MediaFormat.KEY_FRAME_RATE, FPS)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
        }
        val enc = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        codec = enc
        enc.setCallback(object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(c: MediaCodec, index: Int) {}
            override fun onOutputBufferAvailable(c: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                try {
                    if (running && info.size > 0) {
                        val buf = c.getOutputBuffer(index) ?: return
                        val data = ByteArray(info.size)
                        buf.position(info.offset)
                        buf.get(data)
                        var flags = 0
                        if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) flags = flags or Protocol.VIDEO_FLAG_CONFIG
                        if (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0) flags = flags or Protocol.VIDEO_FLAG_KEYFRAME
                        client.sendCameraVideo(flags, info.presentationTimeUs, data)
                    }
                    c.releaseOutputBuffer(index, false)
                } catch (e: Exception) {
                    fail("Camera stopped: ${e.message ?: e.javaClass.simpleName}")
                }
            }
            override fun onError(c: MediaCodec, e: MediaCodec.CodecException) {
                fail("The camera encoder failed: ${e.message}")
            }
            override fun onOutputFormatChanged(c: MediaCodec, format: MediaFormat) {}
        }, handler)
        enc.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val surface = enc.createInputSurface()
        input = surface
        enc.start()

        cm.openCamera(id, object : CameraDevice.StateCallback() {
            override fun onOpened(device: CameraDevice) {
                if (!running) { device.close(); return }
                camera = device
                try {
                    @Suppress("DEPRECATION")
                    device.createCaptureSession(listOf(surface), object : CameraCaptureSession.StateCallback() {
                        override fun onConfigured(s: CameraCaptureSession) {
                            if (!running) return
                            session = s
                            try {
                                val req = device.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
                                    addTarget(surface)
                                    set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, Range(FPS, FPS))
                                }
                                s.setRepeatingRequest(req.build(), null, handler)
                                sendState()
                            } catch (e: Exception) {
                                fail("Could not start the camera: ${e.message}")
                            }
                        }
                        override fun onConfigureFailed(s: CameraCaptureSession) = fail("The camera refused the video size.")
                    }, handler)
                } catch (e: Exception) {
                    fail("Could not start the camera: ${e.message}")
                }
            }
            override fun onDisconnected(device: CameraDevice) = fail("Another app took the camera.")
            override fun onError(device: CameraDevice, error: Int) = fail("The camera reported error $error.")
        }, handler)
    }

    private fun fail(message: String) {
        if (!running) return
        Log.w(TAG, message)
        stop()
        onError(message)
    }

    /** The tablet turned: tell the PC how to stand the picture upright now. */
    fun displayRotated() {
        handler?.post { if (running && session != null) sendState() }
    }

    private fun sendState() {
        val sz = size ?: return
        val rotation = uprightRotation(sensor, displayDegrees(), front)
        if (rotation == sentRotation) return
        sentRotation = rotation
        client.sendCameraState(JSONObject()
            .put("on", true)
            .put("width", sz.width)
            .put("height", sz.height)
            .put("rotation", rotation)
            .put("front", front))
    }

    private fun displayDegrees(): Int {
        val dm = context.getSystemService(DisplayManager::class.java) ?: return 0
        val r = dm.getDisplay(Display.DEFAULT_DISPLAY)?.rotation ?: Surface.ROTATION_0
        return when (r) {
            Surface.ROTATION_90 -> 90
            Surface.ROTATION_180 -> 180
            Surface.ROTATION_270 -> 270
            else -> 0
        }
    }

    fun stop() {
        val wasRunning = running
        running = false
        val h = handler ?: return
        h.post {
            try { session?.close() } catch (ignored: Exception) {}
            try { camera?.close() } catch (ignored: Exception) {}
            try { codec?.stop() } catch (ignored: Exception) {}
            try { codec?.release() } catch (ignored: Exception) {}
            try { input?.release() } catch (ignored: Exception) {}
            session = null; camera = null; codec = null; input = null
            if (wasRunning) client.sendCameraState(JSONObject().put("on", false))
            thread?.quitSafely()
        }
    }

    companion object {
        private const val TAG = "AndroScreen"
        const val FPS = 30
        const val BITRATE = 2_500_000

        /** The camera size closest to 1280x720 with a 16:9-ish shape. */
        fun pickSize(sizes: List<Size>): Size {
            if (sizes.isEmpty()) return Size(1280, 720)
            return sizes.minByOrNull { s ->
                val area = kotlin.math.abs(s.width * s.height - 1280 * 720).toDouble() / (1280 * 720)
                val shape = kotlin.math.abs(s.width.toDouble() / s.height - 16.0 / 9.0)
                area + shape * 2
            }!!
        }
    }
}

/**
 * How far (clockwise, degrees) to turn the camera's picture so it stands
 * upright, given the sensor's mounting and how the tablet is turned.
 */
fun uprightRotation(sensor: Int, display: Int, front: Boolean): Int =
    if (front) (sensor + display) % 360 else (sensor - display + 360) % 360

class MicStreamer(
    private val client: StreamClient,
    private val onError: (String) -> Unit,
) {
    @Volatile private var running = false
    private var thread: Thread? = null

    @SuppressLint("MissingPermission") // Checked by the caller before start().
    fun start() {
        running = true
        thread = Thread({ loop() }, "androscreen-mic").also { it.start() }
    }

    @SuppressLint("MissingPermission")
    private fun loop() {
        var rec: AudioRecord? = null
        try {
            val min = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
            // VOICE_COMMUNICATION turns on the tablet's echo cancelling and noise suppression.
            rec = AudioRecord(MediaRecorder.AudioSource.VOICE_COMMUNICATION, RATE,
                AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, maxOf(min, CHUNK * 2 * 4))
            if (rec.state != AudioRecord.STATE_INITIALIZED) throw IllegalStateException("the microphone is busy")
            rec.startRecording()
            client.sendMicState(JSONObject().put("on", true).put("rate", RATE).put("channels", 1))
            val buf = ByteArray(CHUNK * 2)
            val start = System.nanoTime()
            while (running) {
                var n = 0
                while (n < buf.size && running) {
                    val r = rec.read(buf, n, buf.size - n)
                    if (r < 0) throw IllegalStateException("microphone read failed ($r)")
                    n += r
                }
                if (!running) break
                val pts = (System.nanoTime() - start) / 1000
                client.sendMicAudio(pts, buf.copyOf(n))
            }
        } catch (e: Exception) {
            if (running) {
                running = false
                Log.w("AndroScreen", "microphone stopped", e)
                onError("Microphone stopped: ${e.message ?: e.javaClass.simpleName}")
            }
        } finally {
            try { rec?.stop() } catch (ignored: Exception) {}
            try { rec?.release() } catch (ignored: Exception) {}
            client.sendMicState(JSONObject().put("on", false))
        }
    }

    fun stop() {
        running = false
    }

    companion object {
        const val RATE = 48_000
        /** 20 ms of mono 16-bit audio. */
        const val CHUNK = RATE / 50
    }
}

/** Builds the payloads for camera video and microphone audio (shared with the host's protocol). */
object CaptureProtocol {
    fun video(flags: Int, ptsUs: Long, data: ByteArray): ByteArray =
        ByteBuffer.allocate(9 + data.size).put(flags.toByte()).putLong(ptsUs).put(data).array()

    fun audio(ptsUs: Long, pcm: ByteArray): ByteArray =
        ByteBuffer.allocate(8 + pcm.size).putLong(ptsUs).put(pcm).array()
}
