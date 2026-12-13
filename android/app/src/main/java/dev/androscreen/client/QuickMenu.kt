package dev.androscreen.client

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.GridLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import kotlin.math.abs

/**
 * A floating bubble that unfolds into a panel of actions. Drag the bubble
 * anywhere; it snaps to the nearest side and remembers where it was.
 */
@SuppressLint("ClickableViewAccessibility", "ViewConstructor")
class QuickMenu(
    context: Context,
    private val root: FrameLayout,
    private val prefs: android.content.SharedPreferences,
) {
    /** One button in the panel. [active] highlights toggles that are on. */
    class Item(val label: String, val active: () -> Boolean = { false }, val onClick: () -> Unit)

    /** A titled group of buttons. */
    class Section(val title: String, val items: List<Item>)

    private val ctx = context
    private val dp = context.resources.displayMetrics.density
    private fun px(v: Float) = (v * dp).toInt()

    private val bubble = ImageView(context).apply {
        setImageResource(R.mipmap.ic_launcher)
        background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(Color.argb(200, 17, 24, 39))
            setStroke(px(2f), Color.argb(160, 255, 255, 255))
        }
        setPadding(px(4f), px(4f), px(4f), px(4f))
        alpha = IDLE_ALPHA
        contentDescription = "Quick actions"
        elevation = 8 * dp
    }

    private val panel = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        background = GradientDrawable().apply {
            setColor(Color.argb(240, 17, 24, 39))
            cornerRadius = 16 * dp
        }
        setPadding(px(12f), px(10f), px(12f), px(12f))
        visibility = View.GONE
        elevation = 8 * dp
    }

    private var sections: List<Section> = emptyList()
    var isOpen = false
        private set

    var visible: Boolean = false
        set(v) {
            field = v
            bubble.visibility = if (v) View.VISIBLE else View.GONE
            if (!v) close()
        }

    init {
        val size = px(BUBBLE_DP)
        root.addView(bubble, FrameLayout.LayoutParams(size, size, Gravity.TOP or Gravity.START))
        root.addView(panel, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.START))
        bubble.visibility = View.GONE
        bubble.setOnTouchListener(DragListener())
        root.post { placeBubble(prefs.getFloat("menu_y", 0.3f), prefs.getBoolean("menu_left", false)) }
    }

    fun setSections(s: List<Section>) {
        sections = s
        if (isOpen) build()
    }

    fun toggle() = if (isOpen) close() else open()

    fun open() {
        if (!visible) return
        build()
        isOpen = true
        panel.visibility = View.VISIBLE
        bubble.alpha = 1f
        root.post { placePanel() }
    }

    fun close() {
        isOpen = false
        panel.visibility = View.GONE
        bubble.alpha = IDLE_ALPHA
    }

    /** Re-reads the toggles' state, e.g. after one changed. */
    fun refresh() {
        if (isOpen) build()
    }

    private fun build() {
        panel.removeAllViews()
        for (section in sections) {
            panel.addView(TextView(ctx).apply {
                text = section.title
                textSize = 12f
                setTextColor(Color.rgb(156, 163, 175))
                typeface = Typeface.DEFAULT_BOLD
                setPadding(px(2f), px(6f), 0, px(4f))
            })
            val grid = GridLayout(ctx).apply { columnCount = COLUMNS }
            for (item in section.items) {
                val on = item.active()
                grid.addView(TextView(ctx).apply {
                    text = item.label
                    textSize = 13f
                    gravity = Gravity.CENTER
                    setTextColor(Color.WHITE)
                    background = GradientDrawable().apply {
                        setColor(if (on) Color.rgb(37, 99, 235) else Color.rgb(55, 65, 81))
                        cornerRadius = 10 * dp
                    }
                    setOnClickListener { item.onClick(); refresh() }
                }, GridLayout.LayoutParams().apply {
                    width = px(104f)
                    height = px(44f)
                    setMargins(px(3f), px(3f), px(3f), px(3f))
                })
            }
            panel.addView(grid)
        }
    }

    private fun placeBubble(yFraction: Float, left: Boolean) {
        val size = px(BUBBLE_DP)
        val margin = px(8f)
        val h = (root.height - size).coerceAtLeast(0)
        bubble.x = if (left) margin.toFloat() else (root.width - size - margin).toFloat()
        bubble.y = (yFraction.coerceIn(0f, 1f) * h)
        if (isOpen) placePanel()
    }

    /** Opens the panel beside the bubble, kept on screen. */
    private fun placePanel() {
        val size = px(BUBBLE_DP)
        val pw = panel.width.takeIf { it > 0 } ?: px(360f)
        val ph = panel.height.takeIf { it > 0 } ?: px(300f)
        val onLeft = bubble.x < root.width / 2f
        panel.x = if (onLeft) bubble.x + size + px(8f) else bubble.x - pw - px(8f)
        panel.y = (bubble.y + size / 2f - ph / 2f).coerceIn(px(8f).toFloat(), (root.height - ph - px(8f)).toFloat().coerceAtLeast(0f))
    }

    private inner class DragListener : View.OnTouchListener {
        private var downX = 0f
        private var downY = 0f
        private var startX = 0f
        private var startY = 0f
        private var dragging = false

        override fun onTouch(v: View, e: MotionEvent): Boolean {
            when (e.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = e.rawX; downY = e.rawY
                    startX = v.x; startY = v.y
                    dragging = false
                    v.alpha = 1f
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = e.rawX - downX
                    val dy = e.rawY - downY
                    if (!dragging && abs(dx) + abs(dy) > px(8f)) dragging = true
                    if (dragging) {
                        v.x = (startX + dx).coerceIn(0f, (root.width - v.width).toFloat())
                        v.y = (startY + dy).coerceIn(0f, (root.height - v.height).toFloat())
                        if (isOpen) placePanel()
                    }
                }
                MotionEvent.ACTION_UP -> {
                    if (dragging) {
                        val left = v.x + v.width / 2f < root.width / 2f
                        val yFraction = v.y / (root.height - v.height).coerceAtLeast(1)
                        prefs.edit().putFloat("menu_y", yFraction).putBoolean("menu_left", left).apply()
                        placeBubble(yFraction, left)
                        if (!isOpen) v.alpha = IDLE_ALPHA
                    } else {
                        toggle()
                    }
                }
                MotionEvent.ACTION_CANCEL -> if (!isOpen) v.alpha = IDLE_ALPHA
            }
            return true
        }
    }

    /** Keeps the bubble on screen after a size change (rotation, picture-in-picture). */
    fun relayout() {
        root.post { placeBubble(prefs.getFloat("menu_y", 0.3f), prefs.getBoolean("menu_left", false)) }
    }

    companion object {
        private const val BUBBLE_DP = 52f
        private const val IDLE_ALPHA = 0.55f
        private const val COLUMNS = 3
    }
}
