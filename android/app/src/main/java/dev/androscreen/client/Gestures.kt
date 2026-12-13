package dev.androscreen.client

import kotlin.math.abs
import kotlin.math.hypot

/** Where gesture output goes. Coordinates for [moveTo] are 0..1 over the video. */
interface MouseSink {
    fun moveTo(x: Float, y: Float)
    /** Relative move in PC pixels. */
    fun moveBy(dx: Float, dy: Float)
    fun button(button: Int, down: Boolean)
    /** Notches; [vertical] positive scrolls up, [horizontal] positive scrolls right. */
    fun wheel(vertical: Float, horizontal: Float)
}

/** Runs delayed work (long-press). Android: a Handler. Tests: a fake. */
interface Scheduler {
    fun post(delayMs: Long, r: Runnable)
    fun cancel(r: Runnable)
}

/**
 * Turns finger gestures on the video into mouse input.
 *
 * Mouse mode (the finger is the pointer):
 *  - tap: left click where you tap
 *  - touch and drag: left-button drag
 *  - long-press: right click; keep the finger down and move to hover
 *  - two fingers: scroll; two-finger tap: right click
 *
 * Trackpad mode (the screen is a laptop touchpad):
 *  - slide one finger: move the pointer
 *  - tap: left click; tap then touch and drag: drag
 *  - two fingers: scroll; two-finger tap: right click
 *
 * All positions are view pixels; [width]/[height] is the view size and
 * [density] its pixels per dp.
 */
class Gestures(
    private val sink: MouseSink,
    private val scheduler: Scheduler,
    private val density: Float,
) {
    enum class Mode { MOUSE, TRACKPAD }

    var mode = Mode.MOUSE
        set(value) {
            if (value == field) return
            cancel()
            field = value
        }

    /** Trackpad pointer speed: PC pixels per dp of finger travel, before acceleration. */
    var speed = 1.5f

    private enum class State { IDLE, PENDING, DRAGGING, HOVER, TWO, DONE }

    private var state = State.IDLE
    private val fingers = LinkedHashMap<Int, FloatArray>()
    private var width = 1f
    private var height = 1f
    private var startX = 0f
    private var startY = 0f
    private var downTime = 0L
    private var moved = false
    private var lastTapUp = -10_000L
    private var lastTapX = 0f
    private var lastTapY = 0f
    private var twoStartTime = 0L
    private var twoMoved = false
    private var twoTravel = 0f
    private var lastCx = 0f
    private var lastCy = 0f

    private val slop get() = SLOP_DP * density
    private val scrollStep get() = SCROLL_STEP_DP * density

    private val longPress = Runnable {
        if (state == State.PENDING && mode == Mode.MOUSE) {
            click(Protocol.MOUSE_RIGHT)
            state = State.HOVER
        }
    }

    fun setSize(w: Int, h: Int) {
        width = w.coerceAtLeast(1).toFloat()
        height = h.coerceAtLeast(1).toFloat()
    }

    fun down(id: Int, x: Float, y: Float, time: Long) {
        fingers[id] = floatArrayOf(x, y)
        when (fingers.size) {
            1 -> firstDown(x, y, time)
            2 -> secondDown(time)
            else -> {
                // Three or more fingers: stop whatever was happening.
                endHeld()
                state = State.DONE
            }
        }
    }

    /** [points] maps pointer id to its current position. */
    fun move(points: Map<Int, FloatArray>) {
        val single = fingers.size == 1
        val old = if (single) fingers.values.first().copyOf() else null
        for ((id, p) in points) fingers[id]?.let { it[0] = p[0]; it[1] = p[1] }
        when (state) {
            State.PENDING -> {
                val p = fingers.values.first()
                if (hypot(p[0] - startX, p[1] - startY) > slop) moved = true
                if (mode == Mode.MOUSE) {
                    if (moved) {
                        // Press where the finger first touched, so a drag (text
                        // selection, moving a window) starts exactly there.
                        scheduler.cancel(longPress)
                        sink.moveTo(nx(startX), ny(startY))
                        sink.button(Protocol.MOUSE_LEFT, true)
                        sink.moveTo(nx(p[0]), ny(p[1]))
                        state = State.DRAGGING
                    }
                } else if (old != null) {
                    relative(old, p)
                }
            }
            State.DRAGGING, State.HOVER -> {
                val p = fingers.values.first()
                if (mode == Mode.MOUSE) sink.moveTo(nx(p[0]), ny(p[1]))
                else if (old != null) relative(old, p)
            }
            State.TWO -> scroll()
            else -> {}
        }
    }

    fun up(id: Int, time: Long) {
        if (fingers.remove(id) == null) return
        when (state) {
            State.PENDING -> {
                scheduler.cancel(longPress)
                if (!moved && (mode == Mode.MOUSE || time - downTime < TAP_MS)) {
                    click(Protocol.MOUSE_LEFT)
                    lastTapUp = time
                    lastTapX = startX
                    lastTapY = startY
                }
                state = State.IDLE
            }
            State.DRAGGING -> {
                sink.button(Protocol.MOUSE_LEFT, false)
                state = State.IDLE
            }
            State.HOVER -> state = State.IDLE
            State.TWO -> {
                if (!twoMoved && time - twoStartTime < TAP_MS) click(Protocol.MOUSE_RIGHT)
                state = if (fingers.isEmpty()) State.IDLE else State.DONE
            }
            State.DONE, State.IDLE -> if (fingers.isEmpty()) state = State.IDLE
        }
    }

    /** The system took the gesture away (or the mode changed): release everything. */
    fun cancel() {
        scheduler.cancel(longPress)
        endHeld()
        fingers.clear()
        state = State.IDLE
    }

    private fun firstDown(x: Float, y: Float, time: Long) {
        startX = x
        startY = y
        downTime = time
        moved = false
        if (mode == Mode.MOUSE) {
            sink.moveTo(nx(x), ny(y))
            state = State.PENDING
            scheduler.post(LONG_PRESS_MS, longPress)
        } else if (time - lastTapUp < DOUBLE_TAP_MS && hypot(x - lastTapX, y - lastTapY) < slop * 4) {
            // Tap, then touch again: hold the button for a drag (a second tap
            // without moving makes a double-click).
            sink.button(Protocol.MOUSE_LEFT, true)
            state = State.DRAGGING
            lastTapUp = -10_000L
        } else {
            state = State.PENDING
        }
    }

    private fun secondDown(time: Long) {
        scheduler.cancel(longPress)
        endHeld()
        state = State.TWO
        twoStartTime = time
        twoMoved = false
        twoTravel = 0f
        val (cx, cy) = centroid()
        lastCx = cx
        lastCy = cy
    }

    private fun scroll() {
        if (fingers.size < 2) return
        val (cx, cy) = centroid()
        val dx = cx - lastCx
        val dy = cy - lastCy
        lastCx = cx
        lastCy = cy
        twoTravel += abs(dx) + abs(dy)
        if (twoTravel > slop) twoMoved = true
        if (!twoMoved) return
        // Content follows the fingers, like scrolling on the tablet itself.
        val v = dy / scrollStep
        val h = -dx / scrollStep
        if (v != 0f || h != 0f) sink.wheel(v, h)
    }

    private fun relative(old: FloatArray, p: FloatArray) {
        val dx = p[0] - old[0]
        val dy = p[1] - old[1]
        if (dx == 0f && dy == 0f) return
        // Work in dp so every tablet feels the same. Slow moves are 1:1 for
        // precise pointing; quick flicks speed up (up to 3x) to cross the screen.
        val ddp = hypot(dx, dy) / density
        val accel = 1f + ((ddp - 2f) / 10f).coerceIn(0f, 2f)
        val k = speed * accel / density
        sink.moveBy(dx * k, dy * k)
    }

    private fun endHeld() {
        if (state == State.DRAGGING) sink.button(Protocol.MOUSE_LEFT, false)
    }

    private fun click(button: Int) {
        sink.button(button, true)
        sink.button(button, false)
    }

    private fun centroid(): Pair<Float, Float> {
        var x = 0f
        var y = 0f
        val pts = fingers.values.take(2)
        for (p in pts) { x += p[0]; y += p[1] }
        return x / pts.size to y / pts.size
    }

    private fun nx(x: Float) = (x / width).coerceIn(0f, 1f)
    private fun ny(y: Float) = (y / height).coerceIn(0f, 1f)

    companion object {
        const val SLOP_DP = 8f
        const val SCROLL_STEP_DP = 40f
        const val LONG_PRESS_MS = 500L
        const val TAP_MS = 250L
        const val DOUBLE_TAP_MS = 300L
    }
}
