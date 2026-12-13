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
import java.io.OutputStream
import java.nio.ByteBuffer

/** Files arriving from the PC, saved in Downloads/AndroScreen. */
class IncomingFiles(private val context: Context) {
    private class Incoming(val name: String, val size: Long, val out: OutputStream, val uri: Uri?, val file: File?) {
        var received = 0L
    }

    private val files = HashMap<Int, Incoming>()

    fun offer(payload: ByteArray) {
        val o = JSONObject(String(payload, Charsets.UTF_8))
        val id = o.getInt("id")
        val name = safeName(o.getString("name"))
        val size = o.getLong("size")
        try {
            files[id] = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val values = ContentValues().apply {
                    put(MediaStore.Downloads.DISPLAY_NAME, name)
                    put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/AndroScreen")
                    put(MediaStore.Downloads.IS_PENDING, 1)
                }
                val uri = context.contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                    ?: throw java.io.IOException("could not create $name")
                Incoming(name, size, context.contentResolver.openOutputStream(uri)!!, uri, null)
            } else {
                val dir = File(context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS), "AndroScreen")
                dir.mkdirs()
                val f = unique(dir, name)
                Incoming(name, size, FileOutputStream(f), null, f)
            }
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
            f.out.write(payload, 4, payload.size - 4)
        } catch (e: Exception) {
            Log.w(TAG, "writing ${f.name}", e)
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
        try { f.out.close() } catch (ignored: Exception) {}
        if (f.uri != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            context.contentResolver.update(f.uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
        }
        return f.name
    }

    /** Throws away half-received files (the connection dropped). */
    fun close() {
        for (id in files.keys.toList()) discard(id)
    }

    private fun discard(id: Int) {
        val f = files.remove(id) ?: return
        try { f.out.close() } catch (ignored: Exception) {}
        try {
            if (f.uri != null) context.contentResolver.delete(f.uri, null, null)
            f.file?.delete()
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
        private const val TAG = "AndroScreen"

        fun safeName(name: String): String {
            val base = name.substringAfterLast('/').substringAfterLast('\\')
                .map { if (it.isISOControl() || it in "<>:\"/\\|?*") '_' else it }
                .joinToString("").trim().trimEnd('.', ' ')
            return if (base.isEmpty() || base == "." || base == "..") "file" else base.take(200)
        }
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
