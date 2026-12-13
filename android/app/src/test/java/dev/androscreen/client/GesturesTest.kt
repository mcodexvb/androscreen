package dev.androscreen.client

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class GesturesTest {
    private class Log : MouseSink {
        val events = mutableListOf<String>()
        override fun moveTo(x: Float, y: Float) { events += "to %.2f,%.2f".format(x, y) }
        override fun moveBy(dx: Float, dy: Float) { events += "by" }
        override fun button(button: Int, down: Boolean) { events += "${if (down) "down" else "up"} $button" }
        override fun wheel(vertical: Float, horizontal: Float) { events += "wheel" }
        fun buttons() = events.filter { it.startsWith("down") || it.startsWith("up") }
    }

    private class FakeScheduler : Scheduler {
        val pending = mutableListOf<Runnable>()
        override fun post(delayMs: Long, r: Runnable) { pending += r }
        override fun cancel(r: Runnable) { pending.remove(r) }
        fun fire() { pending.toList().forEach { it.run() }; pending.clear() }
    }

    private fun setup(mode: Gestures.Mode): Triple<Gestures, Log, FakeScheduler> {
        val log = Log()
        val s = FakeScheduler()
        val g = Gestures(log, s, density = 1f)
        g.mode = mode
        g.setSize(1000, 500)
        return Triple(g, log, s)
    }

    private fun pt(x: Float, y: Float) = floatArrayOf(x, y)

    @Test
    fun mouseTapClicksWhereTapped() {
        val (g, log, _) = setup(Gestures.Mode.MOUSE)
        g.down(0, 500f, 250f, 0)
        g.up(0, 100)
        assertEquals("to 0.50,0.50", log.events.first())
        assertEquals(listOf("down 1", "up 1"), log.buttons())
    }

    @Test
    fun mouseDragHoldsLeftButton() {
        val (g, log, _) = setup(Gestures.Mode.MOUSE)
        g.down(0, 100f, 100f, 0)
        g.move(mapOf(0 to pt(200f, 100f)))
        g.move(mapOf(0 to pt(300f, 100f)))
        g.up(0, 400)
        assertEquals(listOf("down 1", "up 1"), log.buttons())
        assertTrue(log.events.contains("to 0.30,0.20"))
        // The button goes down where the finger first touched.
        val down = log.events.indexOf("down 1")
        assertEquals("to 0.10,0.20", log.events[down - 1])
    }

    @Test
    fun mouseLongPressRightClicksThenHovers() {
        val (g, log, s) = setup(Gestures.Mode.MOUSE)
        g.down(0, 100f, 100f, 0)
        s.fire()
        g.move(mapOf(0 to pt(300f, 100f)))
        g.up(0, 900)
        assertEquals(listOf("down 2", "up 2"), log.buttons())
        assertEquals("to 0.30,0.20", log.events.last())
    }

    @Test
    fun twoFingerTapRightClicksAndScrollDoesNot() {
        val (g, log, _) = setup(Gestures.Mode.TRACKPAD)
        g.down(0, 100f, 100f, 0)
        g.down(1, 200f, 100f, 10)
        g.up(0, 100)
        g.up(1, 110)
        assertEquals(listOf("down 2", "up 2"), log.buttons())

        val (g2, log2, _) = setup(Gestures.Mode.MOUSE)
        g2.down(0, 100f, 100f, 0)
        g2.down(1, 200f, 100f, 10)
        g2.move(mapOf(0 to pt(100f, 200f), 1 to pt(200f, 200f)))
        g2.up(0, 300)
        g2.up(1, 310)
        assertTrue(log2.buttons().isEmpty())
        assertTrue(log2.events.contains("wheel"))
    }

    @Test
    fun trackpadMovesRelativeAndTapClicks() {
        val (g, log, _) = setup(Gestures.Mode.TRACKPAD)
        g.down(0, 100f, 100f, 0)
        g.move(mapOf(0 to pt(150f, 100f)))
        g.up(0, 400)
        assertTrue(log.events.contains("by"))
        assertTrue(log.buttons().isEmpty())

        g.down(0, 100f, 100f, 1000)
        g.up(0, 1100)
        assertEquals(listOf("down 1", "up 1"), log.buttons())
    }

    @Test
    fun trackpadTapThenDragDrags() {
        val (g, log, _) = setup(Gestures.Mode.TRACKPAD)
        g.down(0, 100f, 100f, 0)
        g.up(0, 100)
        g.down(0, 102f, 100f, 200)
        g.move(mapOf(0 to pt(200f, 100f)))
        g.up(0, 600)
        assertEquals(listOf("down 1", "up 1", "down 1", "up 1"), log.buttons())
        assertTrue(log.events.contains("by"))
    }
}
