package dev.androscreen.client

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class AppToolsTest {
    private fun ctx(kind: String) = AppTools.Context("x.exe", "X", kind, false)

    @Test
    fun toolsPerKind() {
        assertEquals(AppTools.Action.Present, AppTools.forContext(ctx("presentation")).first().action)
        val browser = AppTools.forContext(ctx("browser"))
        assertEquals(AppTools.Action.Shortcut(Protocol.MOD_ALT, Protocol.KEY_LEFT), browser.first().action)
        assertTrue(AppTools.forContext(ctx("other")).isEmpty())
        for (k in listOf("browser", "document", "spreadsheet", "drawing", "pdf", "media", "code", "files")) {
            val labels = AppTools.forContext(ctx(k)).map { it.label }
            assertTrue(k, labels.isNotEmpty() && labels.size <= 12 && labels.toSet().size == labels.size)
        }
    }
}
