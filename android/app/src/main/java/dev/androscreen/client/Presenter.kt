package dev.androscreen.client

/**
 * Presentation mode: slide keys and the pure logic behind the presenter
 * panel. The keys work in PowerPoint's slide show; the arrows, Escape and B
 * also work in Google Slides, Keynote (through a browser) and most PDF viewers.
 */
object Presenter {
    enum class Action { NEXT, BACK, NONE }

    /** What the pen does on the slide while presenting. */
    enum class PenTool(val label: String) {
        /** PowerPoint's laser pointer (Ctrl+L) follows the pen; touching doesn't click. */
        LASER("Laser"),
        /** PowerPoint's pen (Ctrl+P): touching draws ink on the slide for everyone. */
        INK("Ink"),
        /** PowerPoint's highlighter (Ctrl+I). */
        HIGHLIGHT("Highlight"),
        /** Ink drawn over any app on the PC's screen, shown on the projector. */
        DRAW("Draw (any app)"),
        /** The normal arrow (Ctrl+A): touching clicks, for links and videos. */
        POINTER("Pointer"),
    }

    /** The PowerPoint shortcut that picks [tool]: (mods, key). */
    fun toolShortcut(tool: PenTool): Pair<Int, Int> = when (tool) {
        PenTool.LASER -> Protocol.MOD_CTRL to 'L'.code
        PenTool.INK -> Protocol.MOD_CTRL to 'P'.code
        PenTool.HIGHLIGHT -> Protocol.MOD_CTRL to 'I'.code
        PenTool.POINTER, PenTool.DRAW -> Protocol.MOD_CTRL to 'A'.code
    }

    /** Ink colours for [PenTool.DRAW], ARGB. */
    val INK_COLORS = intArrayOf(
        0xFFEF4444.toInt(), 0xFFFACC15.toInt(), 0xFF22C55E.toInt(), 0xFF3B82F6.toInt(),
        0xFFFFFFFF.toInt(), 0xFF111111.toInt(),
    )

    /** Whether the pen touching the slide presses the left button with [tool]. */
    fun penPresses(tool: PenTool) = tool != PenTool.LASER && tool != PenTool.DRAW

    /**
     * A finger stroke on the slide: a swipe left is the next slide, a swipe
     * right goes back, and a short tap is the next slide, like a clicker.
     * Distances are in dp.
     */
    fun classify(dxDp: Float, dyDp: Float, durationMs: Long): Action {
        val ax = kotlin.math.abs(dxDp)
        val ay = kotlin.math.abs(dyDp)
        if (ax >= SWIPE_DP && ax > ay * 1.5f) return if (dxDp < 0) Action.NEXT else Action.BACK
        if (ax < TAP_SLOP_DP && ay < TAP_SLOP_DP && durationMs < TAP_MS) return Action.NEXT
        return Action.NONE
    }

    /** Elapsed time as m:ss, or h:mm:ss past an hour. */
    fun clock(ms: Long): String {
        val s = (ms / 1000).coerceAtLeast(0)
        val h = s / 3600
        val m = (s / 60) % 60
        val sec = s % 60
        return if (h > 0) "%d:%02d:%02d".format(h, m, sec) else "%d:%02d".format(m, sec)
    }

    const val SWIPE_DP = 60f
    const val TAP_SLOP_DP = 12f
    const val TAP_MS = 300L
}
