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
    /** A keyboard shortcut (Protocol.COMBO_*, MOD_*, key). */
    fun combo(action: Int, mods: Int, key: Int) {}
    /** A gesture took effect (e.g. a drag started); a short vibration. */
    fun feedback() {}
    /**
     * Trackpad pinch: zoom the tablet's view of the PC by [factor] around
     * ([focusX], [focusY]) and move it by ([dx], [dy]), in view pixels.
     */
    fun zoom(factor: Float, focusX: Float, focusY: Float, dx: Float, dy: Float) {}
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
 *  - tap: left click
 *  - drag: press and hold still for a moment, then move; or tap, then touch and move
 *  - two fingers: scroll; two-finger tap: right click
 *  - pinch: zoom the picture on the tablet (and move it while pinching)
 *
 * Both modes:
 *  - three fingers left/right: switch windows (Alt+Tab, live while sliding)
 *  - three fingers up: Task View; three fingers down: show the desktop
 *  - four fingers left/right: switch virtual desktops; up/down as three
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

    private enum class State { IDLE, PENDING, DRAGGING, HOVER, TWO, MULTI, DONE }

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
    private var twoStartDist = 0f
    private var lastDist = 0f
    /** This two-finger gesture is a pinch (zoom), not a scroll. */
    private var zooming = false
    private var scrolling = false
    private var multiCount = 0
    private var multiStartX = 0f
    private var multiStartY = 0f
    private var multiEndX = 0f
    private var multiEndY = 0f
    private var switching = false
    private var switchAnchor = 0f
    private var switchPos = 0

    private val slop get() = SLOP_DP * density
    private val scrollStep get() = SCROLL_STEP_DP * density

    private val longPress = Runnable {
        if (state != State.PENDING) return@Runnable
        if (mode == Mode.MOUSE) {
            click(Protocol.MOUSE_RIGHT)
            state = State.HOVER
        } else if (!moved) {
            // Trackpad: held still, so this is a drag.
            sink.button(Protocol.MOUSE_LEFT, true)
            sink.feedback()
            state = State.DRAGGING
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
            2 -> if (state != State.DONE && state != State.MULTI) secondDown(time)
            3, 4 -> multiDown()
            else -> {}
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
            State.MULTI -> multiMove()
            else -> {}
        }
    }

    fun up(id: Int, time: Long) {
        if (fingers.remove(id) == null) return
        when (state) {
            State.PENDING -> {
                scheduler.cancel(longPress)
                if (!moved) {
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
            State.MULTI -> {
                multiEnd()
                state = if (fingers.isEmpty()) State.IDLE else State.DONE
            }
            State.DONE, State.IDLE -> if (fingers.isEmpty()) state = State.IDLE
        }
    }

    /** The system took the gesture away (or the mode changed): release everything. */
    fun cancel() {
        scheduler.cancel(longPress)
        endHeld()
        if (switching) {
            sink.combo(Protocol.COMBO_UP, Protocol.MOD_ALT, 0)
            switching = false
        }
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
        } else if (time - lastTapUp < DOUBLE_TAP_MS && hypot(x - lastTapX, y - lastTapY) < slop * 6) {
            // Tap, then touch again: hold the button for a drag (a second tap
            // without moving makes a double-click).
            sink.button(Protocol.MOUSE_LEFT, true)
            state = State.DRAGGING
            lastTapUp = -10_000L
        } else {
            state = State.PENDING
            scheduler.post(HOLD_TO_DRAG_MS, longPress)
        }
    }

    private fun multiDown() {
        scheduler.cancel(longPress)
        if (switching) return
        endHeld()
        state = State.MULTI
        multiCount = fingers.size
        val (cx, cy) = centroidAll()
        multiStartX = cx
        multiStartY = cy
        multiEndX = cx
        multiEndY = cy
    }

    private fun multiMove() {
        val (cx, cy) = centroidAll()
        multiEndX = cx
        multiEndY = cy
        val dx = cx - multiStartX
        val dy = cy - multiStartY
        if (multiCount != 3) return
        val step = SWITCH_STEP_DP * density
        if (!switching) {
            if (abs(dx) > SWIPE_START_DP * density && abs(dx) > abs(dy) * 1.5f) {
                // Hold Alt and flip through windows while the fingers slide.
                switching = true
                sink.combo(Protocol.COMBO_DOWN, Protocol.MOD_ALT, 0)
                sink.combo(Protocol.COMBO_TAP, if (dx < 0) Protocol.MOD_SHIFT else 0, Protocol.KEY_TAB)
                switchAnchor = cx
                switchPos = 0
            }
            return
        }
        val p = ((cx - switchAnchor) / step).toInt()
        while (switchPos < p) { sink.combo(Protocol.COMBO_TAP, 0, Protocol.KEY_TAB); switchPos++ }
        while (switchPos > p) { sink.combo(Protocol.COMBO_TAP, Protocol.MOD_SHIFT, Protocol.KEY_TAB); switchPos-- }
    }

    private fun multiEnd() {
        if (switching) {
            // Letting go of Alt picks the highlighted window.
            sink.combo(Protocol.COMBO_UP, Protocol.MOD_ALT, 0)
            switching = false
            return
        }
        val dx = multiEndX - multiStartX
        val dy = multiEndY - multiStartY
        val min = SWIPE_DP * density
        when {
            abs(dy) > min && abs(dy) > abs(dx) -> {
                if (dy < 0) sink.combo(Protocol.COMBO_TAP, Protocol.MOD_WIN, Protocol.KEY_TAB) // Task View
                else sink.combo(Protocol.COMBO_TAP, Protocol.MOD_WIN, 'D'.code) // show desktop
                sink.feedback()
            }
            multiCount >= 4 && abs(dx) > min -> {
                // Swipe left brings in the desktop on the right, like turning a page.
                sink.combo(Protocol.COMBO_TAP, Protocol.MOD_CTRL or Protocol.MOD_WIN,
                    if (dx < 0) Protocol.KEY_RIGHT else Protocol.KEY_LEFT)
                sink.feedback()
            }
        }
    }

    private fun centroidAll(): Pair<Float, Float> {
        var x = 0f
        var y = 0f
        for (p in fingers.values) { x += p[0]; y += p[1] }
        val n = fingers.size.coerceAtLeast(1)
        return x / n to y / n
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
        twoStartDist = spread()
        lastDist = twoStartDist
        zooming = false
        scrolling = false
    }

    /** Distance between the first two fingers. */
    private fun spread(): Float {
        val pts = fingers.values.take(2)
        if (pts.size < 2) return 0f
        return hypot(pts[0][0] - pts[1][0], pts[0][1] - pts[1][1])
    }

    private fun scroll() {
        if (fingers.size < 2) return
        val (cx, cy) = centroid()
        val dx = cx - lastCx
        val dy = cy - lastCy
        lastCx = cx
        lastCy = cy
        val dist = spread()
        // Fingers moving apart or together: a pinch. Decided once per
        // gesture, so a scroll never turns into a zoom halfway.
        if (!zooming && !scrolling && mode == Mode.TRACKPAD &&
            abs(dist - twoStartDist) > PINCH_DP * density) {
            zooming = true
            twoMoved = true
            lastDist = dist
        }
        if (zooming) {
            if (lastDist > 0f && dist > 0f) sink.zoom(dist / lastDist, cx, cy, dx, dy)
            lastDist = dist
            return
        }
        twoTravel += abs(dx) + abs(dy)
        if (twoTravel > slop) twoMoved = true
        if (!twoMoved) return
        scrolling = true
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
        const val PINCH_DP = 24f
        const val LONG_PRESS_MS = 500L
        const val TAP_MS = 250L
        const val DOUBLE_TAP_MS = 350L
        const val HOLD_TO_DRAG_MS = 450L
        const val SWIPE_DP = 60f
        const val SWIPE_START_DP = 40f
        const val SWITCH_STEP_DP = 70f
    }
}
