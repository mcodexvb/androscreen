package dev.androscreen.client

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.util.Log
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.OutputStream
import java.nio.ByteBuffer

/** A file being saved in Downloads/AndroScreen. Not visible to other apps until [commit]. */
class DownloadSink(private val context: Context, offered: String) : FileLink.Sink {
    override val name = safeName(offered)
    private val uri: Uri?
    private val file: File?
    private val out: OutputStream

    init {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, name)
                put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/AndroScreen")
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            uri = context.contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                ?: throw IOException("could not create $name")
            file = null
            out = context.contentResolver.openOutputStream(uri) ?: throw IOException("could not open $name")
        } else {
            val dir = File(context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS), "AndroScreen")
            dir.mkdirs()
            uri = null
            file = unique(dir, name)
            out = FileOutputStream(file)
        }
    }

    override fun write(buf: ByteArray, length: Int) = write(buf, 0, length)

    fun write(buf: ByteArray, offset: Int, length: Int) = out.write(buf, offset, length)

    override fun commit() {
        out.close()
        if (uri != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            context.contentResolver.update(uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
        }
    }

    override fun discard() {
        try { out.close() } catch (ignored: Exception) {}
        try {
            if (uri != null) context.contentResolver.delete(uri, null, null)
            file?.delete()
        } catch (ignored: Exception) {}
    }

    private fun unique(dir: File, name: String): File {
        var f = File(dir, name)
        var n = 2
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        while (f.exists()) f = File(dir, "$stem ($n)$ext").also { n++ }
        return f
    }

    companion object {
        fun safeName(name: String): String {
            val base = name.substringAfterLast('/').substringAfterLast('\\')
                .map { if (it.isISOControl() || it in "<>:\"/\\|?*") '_' else it }
                .joinToString("").trim().trimEnd('.', ' ')
            return if (base.isEmpty() || base == "." || base == "..") "file" else base.take(200)
        }
    }
}

/**
 * Files arriving over the screen connection. Used when there is no
 * [FileLink]: over the internet, or with an older PC app.
 */
class IncomingFiles(private val context: Context) {
    private class Incoming(val size: Long, val sink: DownloadSink) { var received = 0L }

    private val files = HashMap<Int, Incoming>()

    fun offer(payload: ByteArray) {
        val o = JSONObject(String(payload, Charsets.UTF_8))
        val name = o.getString("name")
        try {
            files[o.getInt("id")] = Incoming(o.getLong("size"), DownloadSink(context, name))
        } catch (e: Exception) {
            Log.w(TAG, "could not save $name", e)
        }
    }

    fun data(payload: ByteArray) {
        if (payload.size < 4) return
        val id = ByteBuffer.wrap(payload).getInt()
        val f = files[id] ?: return
        f.received += payload.size - 4
        if (f.received > f.size) {
            discard(id)
            return
        }
        try {
            f.sink.write(payload, 4, payload.size - 4)
        } catch (e: Exception) {
            Log.w(TAG, "writing ${f.sink.name}", e)
            discard(id)
        }
    }

    /** Returns the saved file's name once complete. */
    fun end(payload: ByteArray): String? {
        if (payload.size < 5) return null
        val id = ByteBuffer.wrap(payload).getInt()
        val complete = payload[4].toInt() == 1
        val f = files[id] ?: return null
        if (!complete || f.received != f.size) {
            discard(id)
            return null
        }
        files.remove(id)
        return try {
            f.sink.commit()
            f.sink.name
        } catch (e: Exception) {
            Log.w(TAG, "saving ${f.sink.name}", e)
            f.sink.discard()
            null
        }
    }

    /** Throws away half-received files (the connection dropped). */
    fun close() {
        for (id in files.keys.toList()) discard(id)
    }

    private fun discard(id: Int) {
        files.remove(id)?.sink?.discard()
    }

    companion object {
        private const val TAG = "AndroScreen"
    }
}

/** Name and size of a file the user picked. */
fun describe(context: Context, uri: Uri): Pair<String, Long> {
    var name = "file"
    var size = -1L
    context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
        if (c.moveToFirst()) {
            val n = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            val s = c.getColumnIndex(OpenableColumns.SIZE)
            if (n >= 0 && !c.isNull(n)) name = c.getString(n)
            if (s >= 0 && !c.isNull(s)) size = c.getLong(s)
        }
    }
    return name to size
}

/**
 * Like [describe], with the size always known: the other side needs it up
 * front. What the file itself says wins over what its app reports, which
 * is sometimes the size of another version of a photo.
 */
fun describeExactly(context: Context, uri: Uri): Pair<String, Long> {
    if (uri.scheme == "file") {
        val f = File(uri.path!!)
        return f.name to f.length()
    }
    val cr = context.contentResolver
    val (name, listed) = describe(context, uri)
    val actual = try {
        cr.openAssetFileDescriptor(uri, "r")?.use { it.length } ?: -1L
    } catch (e: java.io.FileNotFoundException) {
        throw e
    } catch (e: Exception) {
        -1L
    }
    if (actual >= 0) return name to actual
    if (listed >= 0) return name to listed
    // A stream without a size: count it.
    var n = 0L
    (cr.openInputStream(uri) ?: throw IOException("$name isn't there any more")).use { s ->
        val b = ByteArray(256 * 1024)
        while (true) { val r = s.read(b); if (r < 0) break; n += r }
    }
    return name to n
}
