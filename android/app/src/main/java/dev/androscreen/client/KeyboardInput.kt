package dev.androscreen.client

import android.content.Context
import android.text.InputType
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager

/**
 * An invisible view that takes the on-screen keyboard's input and forwards
 * it to the PC as text and key presses.
 *
 * Keyboards with suggestions send "composing" text that they keep rewriting.
 * We type the composing text as it changes (backspacing over what changed),
 * so what the PC shows always matches the keyboard.
 */
class KeyboardInput(context: Context, private val target: () -> StreamClient?) : View(context) {
    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    private val imm get() = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager

    /** Kept up to date from the window insets where the system reports it. */
    var isShowing = false

    fun show() {
        requestFocus()
        imm.showSoftInput(this, 0)
        isShowing = true
    }

    fun hide() {
        imm.hideSoftInputFromWindow(windowToken, 0)
        isShowing = false
    }

    fun toggle() = if (isShowing) hide() else show()

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        // Visible-password turns off autocorrect and most composing, which
        // is what a remote keyboard wants.
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or
            InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or
            InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_ACTION_NONE
        return Connection()
    }

    /** Sends a key event (hardware keyboard, or a keyboard that sends key events) to the PC. Returns true if it was sent. */
    fun forwardKey(event: KeyEvent): Boolean {
        val c = target() ?: return false
        if (event.keyCode == KeyEvent.KEYCODE_BACK) return false
        if (event.action == KeyEvent.ACTION_MULTIPLE && event.keyCode == KeyEvent.KEYCODE_UNKNOWN) {
            event.characters?.let { c.sendText(it) }
            return true
        }
        if (event.action != KeyEvent.ACTION_DOWN) return special(event.keyCode) != null
        val key = special(event.keyCode)
        if (key != null) {
            c.sendKey(key)
            return true
        }
        val ch = event.unicodeChar
        if (ch != 0 && (ch and KeyCharacterMapCombining) == 0) {
            c.sendText(String(Character.toChars(ch)))
            return true
        }
        return false
    }

    private inner class Connection : BaseInputConnection(this, false) {
        private var composing = ""

        override fun commitText(text: CharSequence, newCursorPosition: Int): Boolean {
            replaceComposing(text.toString())
            composing = ""
            return true
        }

        override fun setComposingText(text: CharSequence, newCursorPosition: Int): Boolean {
            replaceComposing(text.toString())
            composing = text.toString()
            return true
        }

        override fun finishComposingText(): Boolean {
            composing = ""
            return true
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            val c = target() ?: return true
            repeat(beforeLength.coerceAtMost(MAX_REPEAT)) { c.sendKey(Protocol.KEY_BACKSPACE) }
            repeat(afterLength.coerceAtMost(MAX_REPEAT)) { c.sendKey(Protocol.KEY_DELETE) }
            return true
        }

        override fun sendKeyEvent(event: KeyEvent): Boolean {
            forwardKey(event)
            return true
        }

        override fun performEditorAction(actionCode: Int): Boolean {
            target()?.sendKey(Protocol.KEY_ENTER)
            return true
        }

        /** Types [text] over the current composing text, changing only what differs. */
        private fun replaceComposing(text: String) {
            val c = target() ?: return
            val common = composing.commonPrefixWith(text).length
            val remove = composing.codePointCount(common, composing.length)
            repeat(remove.coerceAtMost(MAX_REPEAT)) { c.sendKey(Protocol.KEY_BACKSPACE) }
            val add = text.substring(common)
            if (add.isNotEmpty()) {
                if (add == "\n") c.sendKey(Protocol.KEY_ENTER) else c.sendText(add)
            }
        }
    }

    companion object {
        private const val MAX_REPEAT = 256
        private const val KeyCharacterMapCombining = android.view.KeyCharacterMap.COMBINING_ACCENT

        fun special(keyCode: Int): Int? = when (keyCode) {
            KeyEvent.KEYCODE_DEL -> Protocol.KEY_BACKSPACE
            KeyEvent.KEYCODE_FORWARD_DEL -> Protocol.KEY_DELETE
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> Protocol.KEY_ENTER
            KeyEvent.KEYCODE_TAB -> Protocol.KEY_TAB
            KeyEvent.KEYCODE_ESCAPE -> Protocol.KEY_ESCAPE
            KeyEvent.KEYCODE_DPAD_LEFT -> Protocol.KEY_LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> Protocol.KEY_RIGHT
            KeyEvent.KEYCODE_DPAD_UP -> Protocol.KEY_UP
            KeyEvent.KEYCODE_DPAD_DOWN -> Protocol.KEY_DOWN
            KeyEvent.KEYCODE_MOVE_HOME -> Protocol.KEY_HOME
            KeyEvent.KEYCODE_MOVE_END -> Protocol.KEY_END
            KeyEvent.KEYCODE_PAGE_UP -> Protocol.KEY_PAGE_UP
            KeyEvent.KEYCODE_PAGE_DOWN -> Protocol.KEY_PAGE_DOWN
            else -> null
        }
    }
}
