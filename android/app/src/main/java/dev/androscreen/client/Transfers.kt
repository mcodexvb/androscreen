package dev.androscreen.client

import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import java.io.IOException
import java.io.InputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.atomic.AtomicLong

/**
 * Files moving between this tablet and a paired PC over a [FileLink], with
 * or without the PC's screen showing. Keeps the queue, opens the link when
 * there is something to do (or while the app is open, so the PC can send),
 * and tries again when the Wi-Fi drops.
 *
 * Everything here runs on the main thread, except where noted.
 */
object Transfers {
    /** What to show while files move. */
    class Progress(
        val title: String,
        val detail: String,
        /** 0..1, or negative when not known yet. */
        val fraction: Float,
    )

    fun interface Ui { fun onTransfers() }

    private class Item(private val app: Context, val uri: Uri, override val name: String, override val size: Long) :
        FileLink.Source {
        override fun open(): InputStream =
            app.contentResolver.openInputStream(uri) ?: throw IOException("it isn't there any more")
        /** Bytes of this file counted in [sentBytes], taken back if it starts over. */
        @Volatile var counted = 0L
        var tries = 0
    }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var app: Context
    private val settings by lazy { Settings(app) }
    private val paired by lazy { PairedHosts(app) }

    @Volatile var ui: Ui? = null

    // Sending. A batch lasts from the first file until nothing is left.
    private val waiting = ArrayDeque<Item>()
    private val inLink = LinkedHashSet<Item>()
    private var preparing = 0
    private var batchFiles = 0
    private var batchBytes = 0L
    private var sentFiles = 0
    private var cancelledFiles = 0
    private val failures = ArrayList<String>()
    private val sentBytes = AtomicLong()
    private var batchStarted = 0L
    /** The PC this batch goes to (certificate fingerprint). */
    private var sendTo: String? = null

    // Receiving.
    private var arriving: String? = null
    private var arrivingSize = 0L
    private var receivedFiles = 0
    private var lastReceived = ""
    private val arrivedBytes = AtomicLong()

    private var link: FileLink? = null
    private var connecting = false
    /** Bumped to make an attempt that is under way stop mattering. */
    private var generation = 0
    /** The connect screen is showing: stay reachable for the PC. */
    private var listening = false
    /** The PC asked for a link during the screen session. */
    private var wanted = false

    private var speed = 0.0
    private var sampleAt = 0L
    private var sampleBytes = 0L

    fun init(context: Context) {
        if (!::app.isInitialized) app = context.applicationContext
    }

    val sending: Boolean get() = preparing > 0 || waiting.isNotEmpty() || inLink.isNotEmpty()
    val busy: Boolean get() = sending || arriving != null
    /** The PC that can send files here right now, or null. */
    val readyFor: String? get() = link?.hostName

    val progress: Progress?
        get() {
            val name = link?.hostName ?: sendTo?.let { paired.get(it)?.name } ?: "the PC"
            val rate = if (speed > 1) " · ${size(speed.toLong())}/s" else ""
            val receiving = arriving
            return when {
                sending && link == null -> Progress("Connecting to $name…", files(batchFiles), -1f)
                sending -> {
                    val done = sentBytes.get().coerceAtMost(batchBytes)
                    val n = (batchFiles - waiting.size - inLink.size + 1).coerceIn(1, maxOf(1, batchFiles))
                    Progress(
                        if (batchFiles > 1) "Sending $n of $batchFiles to $name" else "Sending to $name",
                        "${size(done)} of ${size(batchBytes)}$rate",
                        if (batchBytes > 0) done.toFloat() / batchBytes else -1f)
                }
                receiving != null -> {
                    val done = arrivedBytes.get()
                    Progress("Receiving $receiving", "${size(done)} of ${size(arrivingSize)}$rate",
                        if (arrivingSize > 0) done.toFloat() / arrivingSize else -1f)
                }
                else -> null
            }
        }

    /** Sends files the user picked or shared. [to] is the PC's fingerprint; null means the PC in use. */
    fun send(context: Context, uris: List<Uri>, to: String? = null) {
        init(context)
        if (uris.isEmpty()) return
        // The service keeps the app running, and keeps our permission to
        // read the files after the screen that got them is gone.
        if (!TransferService.start(context, uris, to)) enqueue(uris, to)
    }

    /** The service hands the files over. */
    internal fun enqueue(uris: List<Uri>, to: String?) {
        val target = to ?: Session.fileEndpoint()?.fingerprint ?: link?.fingerprint ?: defaultPc()
        if (target == null) {
            Session.toast("Connect to your PC once to pair with it, then send files.")
            idleCheck()
            return
        }
        if (sending && sendTo != null && sendTo != target) {
            Session.toast("Wait until the files for ${paired.get(sendTo!!)?.name ?: "the other PC"} are sent.")
            return
        }
        if (!sending) {
            batchFiles = 0; batchBytes = 0; sentFiles = 0; cancelledFiles = 0
            failures.clear(); sentBytes.set(0)
            batchStarted = SystemClock.elapsedRealtime()
        }
        sendTo = target
        if (link != null && link?.fingerprint != target) dropLink()
        preparing += 1
        batchFiles += uris.size
        val batch = generationOfQueue
        Thread {
            // Sizes can take a moment (cloud files, long lists).
            val items = uris.map { uri ->
                try {
                    val (name, size) = describeExactly(app, uri)
                    Item(app, uri, name, size) to null
                } catch (e: Exception) {
                    null to (e.message ?: "$e")
                }
            }
            main.post {
                preparing -= 1
                if (batch != generationOfQueue) { idleCheck(); return@post }
                for ((item, error) in items) {
                    if (item == null) { failures += "Could not open a file: $error"; continue }
                    batchBytes += item.size
                    waiting.addLast(item)
                }
                startTicking()
                pump()
                idleCheck()
            }
        }.start()
        startTicking()
        changed()
    }

    /** Bumped by [cancel], so files still being looked up don't join later. */
    private var generationOfQueue = 0

    /** Stops everything that is moving. */
    fun cancel() {
        generationOfQueue += 1
        cancelledFiles += waiting.size
        waiting.clear()
        val l = link
        if (l == null) {
            cancelledFiles += inLink.size
            inLink.clear()
            // Stop an attempt that only served the files.
            if (!keepLink) { generation += 1; connecting = false }
        } else {
            for (i in inLink) l.cancel(i)
            if (arriving != null) l.cancelReceiving()
            // A link stuck on a dead network doesn't get to the files: cut it.
            val queue = generationOfQueue
            main.postDelayed({
                if (link === l && queue == generationOfQueue && busy && waiting.isEmpty()) {
                    cancelledFiles += inLink.size
                    inLink.clear()
                    dropLink()
                    idleCheck()
                    if (keepLink) ensureLink()
                }
            }, 2500)
        }
        idleCheck()
    }

    /** The connect screen came up or went away. */
    fun setListening(on: Boolean) {
        listening = on
        if (on) ensureLink() else closeIfUnused()
    }

    /** The PC has files for us, during the screen session. */
    fun openForSession() {
        wanted = true
        val here = Session.fileEndpoint() ?: return
        if (link != null && link?.fingerprint != here.fingerprint && !busy) dropLink()
        ensureLink()
    }

    /** The screen session started or ended. */
    fun sessionChanged() {
        if (Session.state != Session.State.STREAMING) wanted = false
        closeIfUnused()
    }

    private val keepLink: Boolean
        get() = listening || wanted || (link != null && Session.state == Session.State.STREAMING &&
            Session.fileEndpoint()?.fingerprint == link?.fingerprint)

    private fun closeIfUnused() {
        if (!busy && !keepLink) dropLink()
    }

    private fun dropLink() {
        generation += 1
        connecting = false
        val l = link
        link = null
        arriving = null
        l?.close()
        changed()
    }

    private fun defaultPc(): String? {
        val last = settings.lastPc?.fingerprint?.takeIf { paired.get(it) != null }
        return last ?: paired.all().singleOrNull()?.fingerprint
    }

    // --- the connection ---

    private val retry = Runnable { if (busy || keepLink) ensureLink() }

    private fun ensureLink() {
        if (link != null || connecting || !::app.isInitialized) return
        main.removeCallbacks(retry)
        val here = Session.fileEndpoint()
        val fp = (if (sending) sendTo else null) ?: here?.fingerprint ?: defaultPc() ?: return
        val pc = paired.get(fp) ?: return
        val last = settings.lastPc?.takeIf { it.fingerprint == fp }
        connecting = true
        generation += 1
        val gen = generation
        // Where it was last; if it isn't there, ask the network.
        val known = listOfNotNull(
            here?.takeIf { it.fingerprint == fp }?.let { it.host to it.port },
            last?.takeIf { Networks.isLocalAddressLiteral(it.address) }?.let { it.address to it.port },
        ).distinct()
        Thread {
            val result = runCatching { connect(gen, pc, known) }
            main.post {
                if (gen != generation) {
                    result.getOrNull()?.close()
                    return@post
                }
                connecting = false
                result.mapCatching {
                    if (!it.isOpen) throw IOException("the connection ended at once")
                    it
                }.fold(onSuccess = {
                    link = it
                    linkTries = 0
                    Log.i(TAG, "file link to ${it.hostName} is open")
                    changed()
                    pump()
                }, onFailure = { failedToConnect(it, pc.name) })
            }
        }.start()
    }

    /** On a background thread. */
    private fun connect(gen: Int, pc: PairedHosts.Host, known: List<Pair<String, Int>>): FileLink {
        var problem: Throwable? = null
        fun attempt(host: String, port: Int, timeout: Int): FileLink? = try {
            val raw = Socket()
            try {
                Networks.bindTo(app, host)?.bindSocket(raw)
                raw.connect(InetSocketAddress(host, port), timeout)
            } catch (e: Exception) {
                raw.close()
                throw e
            }
            FileLink.open(raw, host, port, "${Build.MANUFACTURER} ${Build.MODEL}", pc.fingerprint, pc.token,
                DeviceKey::sign, Events(gen))
        } catch (e: SetupException) {
            throw e
        } catch (e: Exception) {
            problem = e
            null
        }
        for ((host, port) in known) attempt(host, port, 1200)?.let { return it }
        for (f in Discovery.scan(app, 1000)) {
            if (f.fingerprint == pc.fingerprint) attempt(f.address, f.port, 3000)?.let { return it }
        }
        throw problem ?: IOException("not found on this network")
    }

    private fun failedToConnect(e: Throwable, name: String) {
        Log.i(TAG, "no file link: ${e.message}")
        val hopeless = e is SetupException
        if (sending) {
            linkTries += 1
            if (hopeless || linkTries >= CONNECT_TRIES) {
                val why = if (hopeless) e.message!! else
                    "Couldn't reach $name. Is AndroScreen sharing on the PC, on the same Wi-Fi or hotspot?"
                linkTries = 0
                failures += why
                waiting.clear()
                inLink.clear()
                idleCheck()
            } else {
                main.postDelayed(retry, 1500)
            }
        }
        if (!sending && keepLink && !hopeless) main.postDelayed(retry, LISTEN_RETRY_MS)
        changed()
    }

    private var linkTries = 0

    private fun pump() {
        if (waiting.isEmpty()) return
        val l = link
        if (l == null) { ensureLink(); return }
        while (true) {
            val i = waiting.removeFirstOrNull() ?: break
            inLink += i
            l.send(i)
        }
        changed()
    }

    /** Reports from the link's threads, passed on to the main thread. */
    private class Events(val gen: Int) : FileLink.Listener {
        private fun onMain(f: () -> Unit) { main.post { if (gen == generation) { f(); changed() } } }

        override fun onOffer(name: String, size: Long): FileLink.Sink {
            val sink = DownloadSink(app, name)
            arrivedBytes.set(0)
            onMain {
                arriving = sink.name
                arrivingSize = size
                TransferService.start(app, emptyList(), null)
                startTicking()
            }
            return sink
        }

        override fun onReceived(bytes: Int) { arrivedBytes.addAndGet(bytes.toLong()) }

        override fun onReceiveEnded(name: String, result: FileLink.Result, error: String?) = onMain {
            arriving = null
            when (result) {
                FileLink.Result.DONE -> { receivedFiles += 1; lastReceived = name }
                FileLink.Result.FAILED -> Session.toast("Could not receive $name. $error")
                FileLink.Result.CANCELLED -> {}
            }
            // The next file usually follows at once: one message for all.
            main.removeCallbacks(receiveSettled)
            main.postDelayed(receiveSettled, 700)
        }

        override fun onSending(file: FileLink.Source) {}

        override fun onSent(file: FileLink.Source, bytes: Int) {
            (file as Item).counted += bytes
            sentBytes.addAndGet(bytes.toLong())
        }

        override fun onSendEnded(file: FileLink.Source, result: FileLink.Result, error: String?) = onMain {
            if (!inLink.remove(file as Item)) return@onMain
            linkTries = 0
            when (result) {
                FileLink.Result.DONE -> sentFiles += 1
                FileLink.Result.CANCELLED -> cancelledFiles += 1
                FileLink.Result.FAILED -> failures += "${file.name}: $error"
            }
            idleCheck()
        }

        override fun onClosed(link: FileLink, error: Throwable?) = onMain {
            Log.i(TAG, "file link closed: ${error?.message}")
            Transfers.link = null
            arriving = null
            // Files the PC hasn't confirmed start over on the next link.
            for (i in inLink.reversed()) {
                sentBytes.addAndGet(-i.counted)
                i.counted = 0
                i.tries += 1
                if (i.tries < FILE_TRIES) waiting.addFirst(i)
                else failures += "${i.name}: the connection kept dropping"
            }
            inLink.clear()
            if (sending || keepLink) main.postDelayed(retry, if (sending) 1000 else LISTEN_RETRY_MS)
            idleCheck()
        }
    }

    private val receiveSettled = Runnable {
        if (arriving != null) return@Runnable
        if (receivedFiles > 0) {
            val text = if (receivedFiles == 1) "Received $lastReceived" else "Received $receivedFiles files"
            receivedFiles = 0
            Session.toast("$text (in Downloads/AndroScreen)")
            TransferService.finished(app, text, "Saved in Downloads/AndroScreen", received = true)
        }
        idleCheck()
    }

    /** Wraps up once nothing is left to send. */
    private fun idleCheck() {
        if (!sending && batchFiles > 0) {
            val name = sendTo?.let { paired.get(it)?.name } ?: "the PC"
            val secs = (SystemClock.elapsedRealtime() - batchStarted) / 1000.0
            val rate = if (secs > 1 && sentFiles > 0 && failures.isEmpty() && cancelledFiles == 0)
                " · ${size((batchBytes / secs).toLong())}/s" else ""
            val text = when {
                failures.isNotEmpty() && sentFiles == 0 -> "Nothing was sent to $name"
                failures.isNotEmpty() -> "Sent $sentFiles of $batchFiles files to $name"
                sentFiles == 0 -> "Sending cancelled"
                cancelledFiles > 0 -> "Cancelled after ${files(sentFiles)}"
                else -> "Sent ${files(sentFiles)} to $name$rate"
            }
            val why = failures.firstOrNull().orEmpty()
            Session.toast(if (why.isEmpty()) text else "$text. $why")
            if (sentFiles > 0 || failures.isNotEmpty()) {
                TransferService.finished(app, text, why.ifEmpty { "Saved in Downloads\\AndroScreen on the PC" }, received = false)
            }
            batchFiles = 0
            sendTo = null
        }
        if (!busy) {
            TransferService.stop()
            closeIfUnused()
        }
        changed()
    }

    // --- showing progress ---

    private val tick = object : Runnable {
        override fun run() {
            if (!busy) { sampleAt = 0; speed = 0.0; return }
            val now = SystemClock.elapsedRealtime()
            val bytes = if (sending) sentBytes.get() else arrivedBytes.get()
            if (sampleAt > 0 && now > sampleAt && bytes >= sampleBytes) {
                val current = (bytes - sampleBytes) * 1000.0 / (now - sampleAt)
                speed = if (speed == 0.0) current else speed * 0.6 + current * 0.4
            }
            sampleAt = now
            sampleBytes = bytes
            changed()
            TransferService.update(app)
            main.postDelayed(this, 500)
        }
    }

    private fun startTicking() {
        main.removeCallbacks(tick)
        main.post(tick)
    }

    private fun changed() { ui?.onTransfers() }

    fun size(bytes: Long): String {
        if (bytes < 1000) return "$bytes B"
        var v = bytes.toDouble()
        var unit = ""
        for (u in listOf("KB", "MB", "GB", "TB")) {
            v /= 1000
            unit = u
            if (v < 999.5) break
        }
        return String.format(java.util.Locale.US, if (v < 10) "%.1f %s" else "%.0f %s", v, unit)
    }

    private fun files(n: Int) = if (n == 1) "1 file" else "$n files"

    private const val TAG = "AndroScreen"
    private const val CONNECT_TRIES = 4
    private const val FILE_TRIES = 4
    private const val LISTEN_RETRY_MS = 6_000L
}

/**
 * Keeps the app and the Wi-Fi awake while files move, with a progress
 * notification. Also holds the permission to read shared files: Android
 * ties it to the intent this service was started with.
 */
class TransferService : android.app.Service() {
    private var wifi: android.net.wifi.WifiManager.WifiLock? = null
    private var cpu: android.os.PowerManager.WakeLock? = null
    private var lastStartId = 0

    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        lastStartId = startId
        Transfers.init(this)
        Session.init(this)
        if (intent?.action == ACTION_CANCEL) {
            Transfers.cancel()
            if (!Transfers.busy) stopSelf(startId)
            return START_NOT_STICKY
        }
        instance = this
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(ID, progress(this),
                    android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
            } else {
                startForeground(ID, progress(this))
            }
        } catch (e: Exception) {
            Log.w("AndroScreen", "could not run in the foreground", e)
        }
        keepAwake()
        val clip = intent?.clipData
        if (clip != null) {
            Transfers.enqueue(List(clip.itemCount) { clip.getItemAt(it).uri }, intent.getStringExtra(EXTRA_TO))
        }
        // A short file may have ended before the service got going.
        if (!Transfers.busy) stopSelf(startId)
        return START_NOT_STICKY
    }

    @Suppress("DEPRECATION")
    private fun keepAwake() {
        if (cpu != null) return
        try {
            val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as android.net.wifi.WifiManager
            // Without this, Wi-Fi power saving slows transfers down when the screen is off.
            wifi = wm.createWifiLock(android.net.wifi.WifiManager.WIFI_MODE_FULL_HIGH_PERF, "androscreen:files")
                .apply { setReferenceCounted(false); acquire() }
            val pm = getSystemService(Context.POWER_SERVICE) as android.os.PowerManager
            cpu = pm.newWakeLock(android.os.PowerManager.PARTIAL_WAKE_LOCK, "androscreen:files")
                .apply { setReferenceCounted(false); acquire(MAX_AWAKE_MS) }
        } catch (e: Exception) {
            Log.w("AndroScreen", "could not keep the Wi-Fi awake", e)
        }
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        try { wifi?.release() } catch (ignored: Exception) {}
        try { cpu?.release() } catch (ignored: Exception) {}
        super.onDestroy()
    }

    companion object {
        private const val ID = 2
        private const val DONE_SENT = 3
        private const val DONE_RECEIVED = 4
        private const val CHANNEL = "transfers"
        private const val ACTION_CANCEL = "dev.androscreen.client.CANCEL_TRANSFERS"
        private const val EXTRA_TO = "to"
        private const val MAX_AWAKE_MS = 3 * 60 * 60 * 1000L

        private var instance: TransferService? = null

        /** False if Android won't let it start now (the app is in the background). */
        fun start(context: Context, uris: List<Uri>, to: String?): Boolean {
            if (uris.isEmpty() && instance != null) return true
            val intent = Intent(context, TransferService::class.java)
            if (uris.isNotEmpty()) {
                val clip = ClipData.newRawUri("files", uris[0])
                for (u in uris.drop(1)) clip.addItem(ClipData.Item(u))
                intent.clipData = clip
                intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                if (to != null) intent.putExtra(EXTRA_TO, to)
            }
            return try {
                context.startForegroundService(intent)
                true
            } catch (e: Exception) {
                Log.w("AndroScreen", "could not start the transfer service", e)
                false
            }
        }

        fun stop() {
            // By start id: a start that is still on its way keeps it running.
            instance?.let { it.stopSelf(it.lastStartId) }
            instance = null
        }

        fun update(context: Context) {
            if (instance == null) return
            notify(context, ID, progress(context))
        }

        fun finished(context: Context, title: String, text: String, received: Boolean) {
            val open = if (received) Intent(android.app.DownloadManager.ACTION_VIEW_DOWNLOADS)
                else Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
            val n = android.app.Notification.Builder(context, channel(context))
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setContentText(text)
                .setAutoCancel(true)
                .setContentIntent(android.app.PendingIntent.getActivity(context, if (received) 11 else 12, open, FLAGS))
                .build()
            notify(context, if (received) DONE_RECEIVED else DONE_SENT, n)
        }

        private const val FLAGS = android.app.PendingIntent.FLAG_IMMUTABLE or android.app.PendingIntent.FLAG_UPDATE_CURRENT

        private fun notify(context: Context, id: Int, n: android.app.Notification) {
            val nm = context.getSystemService(android.app.NotificationManager::class.java)!!
            try { nm.notify(id, n) } catch (ignored: SecurityException) {}
        }

        private fun channel(context: Context): String {
            val nm = context.getSystemService(android.app.NotificationManager::class.java)!!
            if (nm.getNotificationChannel(CHANNEL) == null) {
                nm.createNotificationChannel(
                    android.app.NotificationChannel(CHANNEL, "File transfers", android.app.NotificationManager.IMPORTANCE_LOW)
                        .apply { description = "Shown while files move between the tablet and a PC" })
            }
            return CHANNEL
        }

        private fun progress(context: Context): android.app.Notification {
            val p = Transfers.progress
            val open = android.app.PendingIntent.getActivity(context, 10,
                Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), FLAGS)
            val cancel = android.app.PendingIntent.getService(context, 13,
                Intent(context, TransferService::class.java).setAction(ACTION_CANCEL), FLAGS)
            return android.app.Notification.Builder(context, channel(context))
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(p?.title ?: "Moving files")
                .setContentText(p?.detail.orEmpty())
                .setProgress(1000, ((p?.fraction ?: -1f) * 1000).toInt().coerceAtLeast(0), (p?.fraction ?: -1f) < 0)
                .setContentIntent(open)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .addAction(android.app.Notification.Action.Builder(null, "Cancel", cancel).build())
                .build()
        }
    }
}
