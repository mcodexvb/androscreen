package dev.androscreen.client

import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.Socket
import java.net.SocketTimeoutException
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import javax.net.ssl.SSLSocket

/**
 * A connection to a paired PC that carries only files, both ways, as fast
 * as the network allows (see crates/host/src/filelink.rs). It works next to
 * the screen connection or without one.
 *
 * One thread reads and one writes; the reader never waits for the writer,
 * so files moving both ways at once can't block each other. No Android
 * classes in here, so it can be tested against the real PC program.
 */
class FileLink private constructor(
    private val socket: SSLSocket,
    private val input: DataInputStream,
    private val out: OutputStream,
    val fingerprint: String,
    val hostName: String,
    private val listener: Listener,
) {
    /** A file to send, opened when its turn comes. */
    interface Source {
        val name: String
        val size: Long
        fun open(): InputStream
    }

    /** Where an arriving file goes. */
    interface Sink {
        /** The name it was saved under. */
        val name: String
        fun write(buf: ByteArray, length: Int)
        /** All of it arrived: keep it. */
        fun commit()
        /** Throw away what there is. */
        fun discard()
    }

    enum class Result { DONE, FAILED, CANCELLED }

    /** All calls arrive on the link's own threads. */
    interface Listener {
        /** A file starts arriving. An exception refuses it, with its message as the reason. */
        fun onOffer(name: String, size: Long): Sink
        fun onReceived(bytes: Int)
        fun onReceiveEnded(name: String, result: Result, error: String?)
        fun onSending(file: Source)
        fun onSent(file: Source, bytes: Int)
        /** [Result.DONE] once the PC has saved it. Not called for files the link still had when it closed. */
        fun onSendEnded(file: Source, result: Result, error: String?)
        /** The link is gone; [error] is null if we closed it. */
        fun onClosed(link: FileLink, error: Throwable?)
    }

    private class Incoming(val name: String, val size: Long, val sink: Sink) { var received = 0L }

    private sealed class Task
    private class SendTask(val file: Source) : Task()
    private class FrameTask(val type: Int, val payload: ByteArray) : Task()

    private val tasks = LinkedBlockingQueue<Task>()
    /** Sent but not confirmed yet, by the id on the wire. */
    private val unconfirmed = ConcurrentHashMap<Int, Source>()
    private val cancelled = ConcurrentHashMap.newKeySet<Source>()
    @Volatile private var cancelReceiving = false
    private val open = AtomicBoolean(true)
    @Volatile private var lastWrite = System.nanoTime()

    private fun start() {
        Thread({ readLoop() }, "androscreen-files-in").start()
        Thread({ writeLoop() }, "androscreen-files-out").start()
    }

    val isOpen: Boolean get() = open.get()

    fun send(file: Source) { tasks.add(SendTask(file)) }

    fun cancel(file: Source) { cancelled.add(file) }

    /** Stops the file that is arriving now. */
    fun cancelReceiving() { cancelReceiving = true }

    fun close() {
        open.set(false)
        try { socket.close() } catch (ignored: Exception) {}
    }

    // --- receiving ---

    private fun readLoop() {
        var error: Throwable? = null
        val arriving = HashMap<Int, Incoming>()
        try {
            receive(arriving)
            if (open.get()) error = EOFException("the PC closed the connection")
        } catch (e: Throwable) {
            if (open.get()) error = e
        } finally {
            open.set(false)
            try { socket.close() } catch (ignored: Exception) {}
            for (f in arriving.values) {
                f.sink.discard()
                listener.onReceiveEnded(f.name, Result.FAILED, "The connection ended.")
            }
            listener.onClosed(this, error)
        }
    }

    private fun receive(arriving: HashMap<Int, Incoming>) {
        val buf = ByteArray(Protocol.FILE_LINK_CHUNK)
        fun ack(id: Int, status: Int, reason: String = "") {
            tasks.add(FrameTask(Protocol.FILE_ACK,
                ByteBuffer.allocate(5).putInt(id).put(status.toByte()).array() + reason.toByteArray(Charsets.UTF_8)))
        }
        fun drop(id: Int, status: Int, reason: String) {
            val f = arriving.remove(id) ?: return
            f.sink.discard()
            ack(id, status, reason)
            listener.onReceiveEnded(f.name,
                if (status == Protocol.FILE_CANCELLED) Result.CANCELLED else Result.FAILED, reason)
        }
        while (true) {
            val type = try {
                input.read()
            } catch (e: SocketTimeoutException) {
                // The PC answers our pings, but on a slow network an answer
                // can wait behind megabytes we are still sending.
                if (System.nanoTime() - lastWrite < SILENCE_MS * 1_000_000L) continue
                throw IOException("the PC stopped answering")
            }
            if (type < 0) return
            val length = input.readInt()
            if (length < 0 || length > Protocol.MAX_PAYLOAD) throw IOException("bad payload length $length")
            if (type == Protocol.FILE_DATA) {
                if (length < 4) throw IOException("file data too short")
                val id = input.readInt()
                var left = length - 4
                while (left > 0) {
                    val n = input.read(buf, 0, minOf(left, buf.size))
                    if (n < 0) throw EOFException("the connection ended")
                    left -= n
                    // Data of a file we refused is still on its way; skip it.
                    val f = arriving[id] ?: continue
                    f.received += n
                    when {
                        cancelReceiving -> { cancelReceiving = false; drop(id, Protocol.FILE_CANCELLED, "") }
                        f.received > f.size -> drop(id, Protocol.FILE_FAILED, "The file was bigger than announced.")
                        else -> try {
                            f.sink.write(buf, n)
                            listener.onReceived(n)
                        } catch (e: IOException) {
                            drop(id, Protocol.FILE_FAILED, "Could not write the file: ${e.message}")
                        }
                    }
                }
                continue
            }
            val payload = ByteArray(length)
            input.readFully(payload)
            when (type) {
                Protocol.FILE_OFFER -> {
                    val o = JSONObject(String(payload, Charsets.UTF_8))
                    val id = o.getInt("id")
                    drop(id, Protocol.FILE_FAILED, "The PC started another file.")
                    cancelReceiving = false
                    try {
                        val size = o.getLong("size")
                        val sink = listener.onOffer(o.getString("name"), size)
                        arriving[id] = Incoming(sink.name, size, sink)
                    } catch (e: Exception) {
                        ack(id, Protocol.FILE_FAILED, "The tablet could not save it: ${e.message}")
                    }
                }
                Protocol.FILE_END -> {
                    if (payload.size < 5) continue
                    val id = ByteBuffer.wrap(payload).getInt()
                    val f = arriving[id] ?: continue
                    val complete = payload[4].toInt() == 1
                    when {
                        complete && f.received == f.size -> try {
                            f.sink.commit()
                            arriving.remove(id)
                            ack(id, Protocol.FILE_SAVED)
                            listener.onReceiveEnded(f.name, Result.DONE, null)
                        } catch (e: Exception) {
                            drop(id, Protocol.FILE_FAILED, "Could not save the file: ${e.message}")
                        }
                        complete -> drop(id, Protocol.FILE_FAILED, "The file arrived incomplete.")
                        else -> drop(id, Protocol.FILE_CANCELLED, "")
                    }
                }
                Protocol.FILE_ACK -> {
                    if (payload.size < 5) continue
                    val file = unconfirmed.remove(ByteBuffer.wrap(payload).getInt()) ?: continue
                    when (payload[4].toInt()) {
                        Protocol.FILE_SAVED -> listener.onSendEnded(file, Result.DONE, null)
                        Protocol.FILE_CANCELLED -> listener.onSendEnded(file, Result.CANCELLED, "Cancelled on the PC.")
                        else -> listener.onSendEnded(file, Result.FAILED, String(payload, 5, payload.size - 5, Charsets.UTF_8))
                    }
                }
                Protocol.PING -> tasks.add(FrameTask(Protocol.PONG, payload))
                Protocol.ERROR -> throw IOException(String(payload, Charsets.UTF_8))
            }
        }
    }

    // --- sending ---

    private fun frame(type: Int, payload: ByteArray) {
        writeWhole(out, type, payload)
        lastWrite = System.nanoTime()
    }

    private fun writeLoop() {
        var nextId = 0
        val later = ArrayDeque<Source>()
        try {
            while (open.get()) {
                val task = if (later.isEmpty()) tasks.poll(PING_MS, TimeUnit.MILLISECONDS) else tasks.poll()
                when (task) {
                    is FrameTask -> frame(task.type, task.payload)
                    is SendTask -> later.addLast(task.file)
                    null -> {
                        val file = later.removeFirstOrNull()
                        if (file == null) frame(Protocol.PING, Protocol.u64(System.nanoTime()))
                        else sendFile(++nextId, file, later)
                    }
                }
            }
        } catch (e: Throwable) {
            // The reader notices the closed socket and reports it.
            try { socket.close() } catch (ignored: Exception) {}
        }
    }

    private fun sendFile(id: Int, file: Source, later: ArrayDeque<Source>) {
        if (cancelled.remove(file)) {
            listener.onSendEnded(file, Result.CANCELLED, null)
            return
        }
        val stream = try { file.open() } catch (e: Exception) {
            listener.onSendEnded(file, Result.FAILED, "Could not open the file: ${e.message}")
            return
        }
        stream.use {
            unconfirmed[id] = file
            listener.onSending(file)
            frame(Protocol.FILE_OFFER, JSONObject().put("id", id).put("name", file.name).put("size", file.size)
                .toString().toByteArray(Charsets.UTF_8))
            // One buffer holds a whole FILE_DATA message: type, length, id, data.
            val buf = ByteArray(HEAD + Protocol.FILE_LINK_CHUNK)
            val head = ByteBuffer.wrap(buf)
            var sent = 0L
            var lastPing = System.nanoTime()
            var problem: String? = null
            var stopped = false
            while (true) {
                // Answers about arriving files don't wait for this one.
                while (true) {
                    when (val t = tasks.poll() ?: break) {
                        is FrameTask -> frame(t.type, t.payload)
                        is SendTask -> later.addLast(t.file)
                    }
                }
                if (cancelled.remove(file)) { stopped = true; break }
                // The PC refused it, or it was cancelled there.
                if (!unconfirmed.containsKey(id)) break
                val n = try { fill(stream, buf) } catch (e: IOException) {
                    problem = "Could not read the file: ${e.message}"
                    break
                }
                if (n == 0) break
                if (sent + n > file.size) { problem = CHANGED; break }
                head.put(0, Protocol.FILE_DATA.toByte()).putInt(1, n + 4).putInt(5, id)
                out.write(buf, 0, HEAD + n)
                val now = System.nanoTime()
                lastWrite = now
                sent += n
                listener.onSent(file, n)
                if (now - lastPing > PING_MS * 1_000_000L) {
                    lastPing = now
                    frame(Protocol.PING, Protocol.u64(now))
                }
            }
            if (!stopped && problem == null && sent != file.size && unconfirmed.containsKey(id)) problem = CHANGED
            val complete = !stopped && problem == null && sent == file.size
            // Whoever takes it out of `unconfirmed` reports how it ended.
            val ours = !complete && unconfirmed.remove(id) != null
            frame(Protocol.FILE_END, ByteBuffer.allocate(5).putInt(id).put((if (complete) 1 else 0).toByte()).array())
            if (ours) listener.onSendEnded(file, if (stopped) Result.CANCELLED else Result.FAILED, problem)
        }
    }

    /** Reads until the buffer is full, so small reads don't become small messages. */
    private fun fill(s: InputStream, buf: ByteArray): Int {
        var n = 0
        while (n < buf.size - HEAD) {
            val r = s.read(buf, HEAD + n, buf.size - HEAD - n)
            if (r < 0) break
            n += r
        }
        return n
    }

    companion object {
        private const val HEAD = 9
        private const val PING_MS = 5_000L
        private const val SILENCE_MS = 20_000L
        private const val CHANGED = "The file changed while it was being sent."

        /** One write per message: the TLS stream sends each write by itself. */
        private fun writeWhole(out: OutputStream, type: Int, payload: ByteArray) {
            out.write(ByteBuffer.allocate(5 + payload.size).put(type.toByte()).putInt(payload.size).put(payload).array())
            out.flush()
        }

        /**
         * Logs in over [raw] (already connected) and starts the link. Only
         * for paired PCs: [fingerprint] must match the PC's certificate, and
         * [sign] proves this is the device that paired.
         */
        fun open(
            raw: Socket, host: String, port: Int, deviceName: String, fingerprint: String, token: String,
            sign: (ByteArray) -> ByteArray?, listener: Listener,
        ): FileLink {
            try {
                raw.tcpNoDelay = true
                raw.soTimeout = SILENCE_MS.toInt()
                val s = Tls.wrap(raw, host, port)
                val seen = Pairing.hex(Tls.peerFingerprint(s))
                if (seen != fingerprint) throw IOException("another computer answered at $host")
                val input = DataInputStream(BufferedInputStream(s.inputStream, 1 shl 16))
                val out = s.outputStream
                fun write(type: Int, payload: ByteArray) = writeWhole(out, type, payload)
                fun read(): Protocol.Frame {
                    val f = Protocol.read(input) ?: throw EOFException("the PC closed the connection")
                    if (f.type == Protocol.ERROR) throw SetupException(String(f.payload, Charsets.UTF_8))
                    return f
                }
                write(Protocol.HELLO, Protocol.hello(Protocol.HelloInfo(deviceName, 0, 0, 0), token, false,
                    purpose = Protocol.PURPOSE_FILES))
                var first = read()
                if (first.type == Protocol.AUTH_CHALLENGE) {
                    val fp = fingerprint.chunked(2).map { it.toInt(16).toByte() }.toByteArray()
                    val signature = sign(DeviceKey.authMessage(fp, first.payload))
                        ?: throw SetupException("This tablet's security key is gone. Remove it on the PC and pair again.")
                    write(Protocol.AUTH_PROOF, signature)
                    first = read()
                }
                if (first.type != Protocol.FILES_READY) {
                    throw SetupException("Update AndroScreen on the PC to send files to it.")
                }
                val name = JSONObject(String(first.payload, Charsets.UTF_8)).optString("host_name", host)
                return FileLink(s, input, out, fingerprint, name, listener).also { it.start() }
            } catch (e: Throwable) {
                try { raw.close() } catch (ignored: Exception) {}
                throw e
            }
        }
    }
}
