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
import android.widget.HorizontalScrollView
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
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

    // The panel: one row of tabs (one per section), and the chosen
    // section's buttons below, scrolling when they don't fit. Kept to the
    // screen in both directions, so it works on small phones too.
    private val panel = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        background = GradientDrawable().apply {
            setColor(Color.argb(242, 17, 24, 39))
            cornerRadius = 18 * dp
            setStroke(px(1f), Color.argb(60, 255, 255, 255))
        }
        setPadding(px(10f), px(10f), px(10f), px(10f))
        visibility = View.GONE
        elevation = 8 * dp
        // Taps inside the panel don't fall through to the PC picture.
        isClickable = true
    }
    private val tabs = LinearLayout(context).apply { orientation = LinearLayout.HORIZONTAL }
    private val tabScroll = HorizontalScrollView(context).apply {
        isHorizontalScrollBarEnabled = false
        addView(tabs)
    }
    private val grid = GridLayout(context)
    private val body = ScrollView(context).apply {
        isVerticalScrollBarEnabled = false
        addView(grid)
    }
    private var current = prefs.getString("menu_tab", null)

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
        panel.addView(tabScroll, LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        panel.addView(body, LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = px(8f) })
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

    /** How many buttons fit in a row: 3 on a phone, up to 4 on a tablet. */
    private fun columns(): Int {
        val avail = (root.width - px(40f)).coerceAtLeast(px(200f))
        return (avail / px(BUTTON_DP + 6f)).coerceIn(2, 4)
    }

    private fun build() {
        if (sections.isEmpty()) return
        val shown = sections.firstOrNull { it.title == current } ?: sections.first()
        current = shown.title
        tabs.removeAllViews()
        for (section in sections) {
            val selected = section === shown
            tabs.addView(TextView(ctx).apply {
                text = section.title
                textSize = 13f
                typeface = if (selected) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
                setTextColor(if (selected) Color.WHITE else Color.rgb(156, 163, 175))
                setPadding(px(12f), px(7f), px(12f), px(7f))
                background = GradientDrawable().apply {
                    cornerRadius = 16 * dp
                    setColor(if (selected) Color.rgb(37, 99, 235) else Color.TRANSPARENT)
                }
                setOnClickListener {
                    current = section.title
                    prefs.edit().putString("menu_tab", section.title).apply()
                    build()
                    root.post { placePanel() }
                }
            }, LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { marginEnd = px(4f) })
        }
        grid.removeAllViews()
        grid.columnCount = columns()
        for (item in shown.items) {
            val on = item.active()
            grid.addView(TextView(ctx).apply {
                text = item.label
                textSize = 13f
                gravity = Gravity.CENTER
                maxLines = 2
                setTextColor(Color.WHITE)
                setPadding(px(4f), 0, px(4f), 0)
                background = GradientDrawable().apply {
                    setColor(if (on) Color.rgb(37, 99, 235) else Color.rgb(45, 55, 72))
                    cornerRadius = 12 * dp
                }
                setOnClickListener { item.onClick(); refresh() }
            }, GridLayout.LayoutParams().apply {
                width = px(BUTTON_DP)
                height = px(46f)
                setMargins(px(3f), px(3f), px(3f), px(3f))
            })
        }
        // Never taller or wider than the screen (small phones, landscape).
        val maxW = (root.width - px(16f)).coerceAtLeast(px(160f))
        val maxH = (root.height - px(16f)).coerceAtLeast(px(120f))
        tabScroll.layoutParams = (tabScroll.layoutParams as LinearLayout.LayoutParams).apply {
            width = minOf(maxW - px(20f), grid.columnCount * px(BUTTON_DP + 6f))
        }
        val rows = (shown.items.size + grid.columnCount - 1) / grid.columnCount
        val wanted = rows * px(52f)
        body.layoutParams = (body.layoutParams as LinearLayout.LayoutParams).apply {
            height = minOf(wanted, (maxH - px(70f)).coerceAtLeast(px(52f)))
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

    /** Opens the panel beside the bubble, or centred when there's no room beside it; always on screen. */
    private fun placePanel() {
        val size = px(BUBBLE_DP)
        val gap = px(8f).toFloat()
        val pw = panel.width.takeIf { it > 0 } ?: px(360f)
        val ph = panel.height.takeIf { it > 0 } ?: px(300f)
        val onLeft = bubble.x < root.width / 2f
        var x = if (onLeft) bubble.x + size + gap else bubble.x - pw - gap
        val fits = x >= gap && x + pw <= root.width - gap
        if (!fits) x = (root.width - pw) / 2f
        panel.x = clamp(x, gap, root.width - pw - gap)
        val y = if (fits) bubble.y + size / 2f - ph / 2f else bubble.y + size + gap
        panel.y = clamp(if (!fits && y + ph > root.height - gap) bubble.y - ph - gap else y, gap, root.height - ph - gap)
    }

    /** Like coerceIn, but never throws when the panel is bigger than the room. */
    private fun clamp(v: Float, lo: Float, hi: Float): Float = if (hi < lo) lo else v.coerceIn(lo, hi)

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
                        v.x = clamp(startX + dx, 0f, (root.width - v.width).toFloat())
                        v.y = clamp(startY + dy, 0f, (root.height - v.height).toFloat())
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
        private const val BUTTON_DP = 98f
    }
}
