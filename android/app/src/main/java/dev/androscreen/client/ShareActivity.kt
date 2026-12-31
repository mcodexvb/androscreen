package dev.androscreen.client

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.widget.ArrayAdapter

/**
 * AndroScreen in Android's Share menu: pick the PC, and the files are on
 * their way. The screen doesn't have to be shared. Always asks, so another
 * app can't use this to put files on the PC by itself.
 */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Session.init(this)
        Transfers.init(this)
        val shared = sharedText()
        val uris = sharedFiles()
        if (uris.isEmpty() && shared == null) {
            Session.toast("There is nothing here AndroScreen can send.")
            finish()
            return
        }
        val pcs = PairedHosts(this)
        val last = Settings(this).lastPc?.fingerprint
        val known = pcs.all().sortedByDescending { it.fingerprint == last }
        if (known.isEmpty()) {
            AlertDialog.Builder(this)
                .setTitle("Pair with your PC first")
                .setMessage("Open AndroScreen and connect to your PC once. After that you can send files to it from here.")
                .setPositiveButton("Open AndroScreen") { _, _ -> startActivity(Intent(this, MainActivity::class.java)) }
                .setNegativeButton("Cancel", null)
                .setOnDismissListener { finish() }
                .show()
            return
        }
        val names = ArrayAdapter(this, android.R.layout.simple_list_item_1, known.map { it.name }.toMutableList())
        val what = when {
            uris.isEmpty() -> "text"
            uris.size == 1 -> "1 file"
            else -> "${uris.size} files"
        }
        AlertDialog.Builder(this)
            .setTitle("Send $what to")
            .setAdapter(names) { _, i ->
                Transfers.send(this, uris.ifEmpty { listOf(textFile(shared!!)) }, known[i].fingerprint)
            }
            .setNegativeButton("Cancel", null)
            .setOnDismissListener { finish() }
            .show()
        // Say which of them are here, without making anyone wait for it.
        Thread {
            val here = try { Discovery.scan(applicationContext, 1200) } catch (e: Exception) { emptyList() }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                val labels = known.map { pc ->
                    if (here.any { it.fingerprint == pc.fingerprint }) "${pc.name}  ·  on this network" else pc.name
                }
                names.clear()
                names.addAll(labels)
            }
        }.start()
    }

    /** Only content links: a file path from another app could point into our own private files. */
    private fun sharedFiles(): List<Uri> {
        val i = intent ?: return emptyList()
        @Suppress("DEPRECATION")
        val list: List<Uri?> = when (i.action) {
            Intent.ACTION_SEND -> listOf(
                if (Build.VERSION.SDK_INT >= 33) i.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                else i.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))
            Intent.ACTION_SEND_MULTIPLE ->
                (if (Build.VERSION.SDK_INT >= 33) i.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                else i.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)).orEmpty()
            else -> emptyList()
        }
        return list.filterNotNull().filter { it.scheme == "content" }
    }

    private fun sharedText(): String? =
        intent?.takeIf { it.action == Intent.ACTION_SEND }?.getCharSequenceExtra(Intent.EXTRA_TEXT)
            ?.toString()?.takeIf { it.isNotBlank() }

    /** Shared text or a link arrives on the PC as a small text file. */
    private fun textFile(text: String): Uri {
        val stamp = java.text.SimpleDateFormat("yyyy-MM-dd HHmmss", java.util.Locale.US).format(java.util.Date())
        val dir = java.io.File(cacheDir, "shared").apply { mkdirs() }
        // Earlier ones have been sent by now.
        dir.listFiles()?.filter { it.lastModified() < System.currentTimeMillis() - 24 * 3600_000L }?.forEach { it.delete() }
        return Uri.fromFile(java.io.File(dir, "Shared text $stamp.txt").apply { writeText(text) })
    }
}
