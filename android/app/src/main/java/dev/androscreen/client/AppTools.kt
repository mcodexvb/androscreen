package dev.androscreen.client

/**
 * Tools the quick menu offers for the app in front on the PC. The PC sends
 * only the program's name and kind (see the host's appctx.rs).
 */
object AppTools {
    data class Context(val exe: String, val name: String, val kind: String, val slideshow: Boolean)

    sealed class Action {
        data class Shortcut(val mods: Int, val key: Int) : Action()
        /** Ctrl + mouse wheel: zoom in (+1) or out (-1) in most apps. */
        data class Zoom(val direction: Int) : Action()
        /** Open the presenter bar. */
        object Present : Action()
        /** Start drawing (the tablet's Draw mode). */
        object Draw : Action()
    }

    data class Tool(val label: String, val action: Action)

    private const val C = Protocol.MOD_CTRL
    private const val S = Protocol.MOD_SHIFT
    private const val A = Protocol.MOD_ALT
    private fun key(label: String, mods: Int, key: Int) = Tool(label, Action.Shortcut(mods, key))
    private fun ch(c: Char) = c.code
    private val F5 = Protocol.KEY_F1 + 4

    fun forContext(c: Context): List<Tool> = when (c.kind) {
        "presentation" -> listOf(
            Tool("Presenter", Action.Present),
            key("Start show", 0, F5),
            key("From here", S, F5),
            key("New slide", C, ch('M')),
            key("Duplicate", C, ch('D')),
            key("Undo", C, ch('Z')),
            key("Save", C, ch('S')),
        )
        "browser" -> listOf(
            key("Back", A, Protocol.KEY_LEFT),
            key("Forward", A, Protocol.KEY_RIGHT),
            key("Reload", 0, F5),
            key("New tab", C, ch('T')),
            key("Close tab", C, ch('W')),
            key("Next tab", C, Protocol.KEY_TAB),
            key("Reopen tab", C or S, ch('T')),
            key("Address bar", C, ch('L')),
            Tool("Zoom in", Action.Zoom(1)),
            Tool("Zoom out", Action.Zoom(-1)),
            key("Full screen", 0, Protocol.KEY_F1 + 10),
        )
        "document" -> listOf(
            key("Bold", C, ch('B')),
            key("Italic", C, ch('I')),
            key("Underline", C, ch('U')),
            key("Undo", C, ch('Z')),
            key("Redo", C, ch('Y')),
            key("Find", C, ch('F')),
            key("Save", C, ch('S')),
            Tool("Zoom in", Action.Zoom(1)),
            Tool("Zoom out", Action.Zoom(-1)),
        )
        "spreadsheet" -> listOf(
            key("Next sheet", C, Protocol.KEY_PAGE_DOWN),
            key("Prev sheet", C, Protocol.KEY_PAGE_UP),
            key("Fill down", C, ch('D')),
            key("Edit cell", 0, Protocol.KEY_F1 + 1),
            key("Undo", C, ch('Z')),
            key("Find", C, ch('F')),
            key("Save", C, ch('S')),
            Tool("Zoom in", Action.Zoom(1)),
            Tool("Zoom out", Action.Zoom(-1)),
        )
        "drawing" -> listOf(
            key("Undo", C, ch('Z')),
            key("Redo", C or S, ch('Z')),
            key("Brush", 0, ch('B')),
            key("Eraser", 0, ch('E')),
            Tool("Zoom in", Action.Zoom(1)),
            Tool("Zoom out", Action.Zoom(-1)),
            key("Save", C, ch('S')),
        )
        "pdf" -> listOf(
            key("Next page", 0, Protocol.KEY_PAGE_DOWN),
            key("Prev page", 0, Protocol.KEY_PAGE_UP),
            key("First page", 0, Protocol.KEY_HOME),
            Tool("Zoom in", Action.Zoom(1)),
            Tool("Zoom out", Action.Zoom(-1)),
            key("Find", C, ch('F')),
            Tool("Annotate", Action.Draw),
        )
        "media" -> listOf(
            key("Play/Pause", 0, Protocol.KEY_SPACE),
            key("Back 10 s", 0, Protocol.KEY_LEFT),
            key("Ahead 10 s", 0, Protocol.KEY_RIGHT),
            key("Full screen", 0, ch('F')),
        )
        "code" -> listOf(
            key("Commands", C or S, ch('P')),
            key("Go to file", C, ch('P')),
            key("Find", C, ch('F')),
            key("Search all", C or S, ch('F')),
            key("Undo", C, ch('Z')),
            key("Save", C, ch('S')),
            key("Run", 0, F5),
        )
        "files" -> listOf(
            key("Back", A, Protocol.KEY_LEFT),
            key("Up", A, Protocol.KEY_UP),
            key("New folder", C or S, ch('N')),
            key("Rename", 0, Protocol.KEY_F1 + 1),
            key("Copy", C, ch('C')),
            key("Paste", C, ch('V')),
            key("Delete", 0, Protocol.KEY_DELETE),
        )
        else -> emptyList()
    }
}
