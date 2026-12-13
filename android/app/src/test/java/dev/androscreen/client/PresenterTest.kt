package dev.androscreen.client

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PresenterTest {
    @Test
    fun swipesAndTaps() {
        assertEquals(Presenter.Action.NEXT, Presenter.classify(-120f, 10f, 200))
        assertEquals(Presenter.Action.BACK, Presenter.classify(120f, -10f, 200))
        assertEquals(Presenter.Action.NEXT, Presenter.classify(3f, 2f, 120))
        // A long press, a vertical drag and a short wobble do nothing.
        assertEquals(Presenter.Action.NONE, Presenter.classify(2f, 2f, 900))
        assertEquals(Presenter.Action.NONE, Presenter.classify(30f, 200f, 200))
        assertEquals(Presenter.Action.NONE, Presenter.classify(30f, 0f, 200))
    }

    @Test
    fun clockAndTools() {
        assertEquals("0:00", Presenter.clock(0))
        assertEquals("1:05", Presenter.clock(65_000))
        assertEquals("1:00:01", Presenter.clock(3_601_000))
        assertFalse(Presenter.penPresses(Presenter.PenTool.LASER))
        assertTrue(Presenter.penPresses(Presenter.PenTool.INK))
        assertEquals(Protocol.MOD_CTRL to 'L'.code, Presenter.toolShortcut(Presenter.PenTool.LASER))
    }
}
