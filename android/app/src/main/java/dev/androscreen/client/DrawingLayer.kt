package dev.androscreen.client

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.view.MotionEvent
import android.view.View

/**
 * Draws over the PC's picture with the S Pen (or a finger). The drawing stays
 * on the tablet; Save combines it with the picture into one image.
 *
 * Pen pressure sets the line width. The pen's eraser end, or the side button
 * held while drawing, erases whole strokes it touches.
 */
@SuppressLint("ViewConstructor")
class DrawingLayer(context: Context) : View(context) {
    private class Stroke(val path: Path, val paint: Paint, val bounds: RectF, val points: MutableList<FloatArray>)

    private val strokes = mutableListOf<Stroke>()
    private var current: Stroke? = null
    private val dp = context.resources.displayMetrics.density

    var color: Int = Color.rgb(239, 68, 68)
    /** Line width in dp at full pressure. */
    var lineWidthDp = 4f

    val isEmpty get() = strokes.isEmpty()

    fun undo() {
        if (strokes.isNotEmpty()) strokes.removeAt(strokes.size - 1)
        invalidate()
    }

    fun clear() {
        strokes.clear()
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        for (s in strokes) canvas.drawPath(s.path, s.paint)
    }

    /** Draws the strokes onto [bitmap], scaling from this view's size. */
    fun drawOnto(bitmap: Bitmap) {
        val c = Canvas(bitmap)
        c.scale(bitmap.width / viewWidth(), bitmap.height / viewHeight())
        for (s in strokes) c.drawPath(s.path, s.paint)
    }

    private fun viewWidth() = getWidth().coerceAtLeast(1).toFloat()
    private fun viewHeight() = getHeight().coerceAtLeast(1).toFloat()

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(e: MotionEvent): Boolean {
        val erasing = e.getToolType(0) == MotionEvent.TOOL_TYPE_ERASER ||
            (e.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY) != 0
        if (erasing) {
            eraseAt(e.x, e.y)
            current = null
            return true
        }
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
                    style = Paint.Style.STROKE
                    strokeCap = Paint.Cap.ROUND
                    strokeJoin = Paint.Join.ROUND
                    color = this@DrawingLayer.color
                    // Pressure varies within a stroke; use the first touch's for the whole line.
                    strokeWidth = lineWidthDp * dp * (0.4f + 0.8f * e.pressure.coerceIn(0f, 1f))
                }
                val path = Path().apply { moveTo(e.x, e.y) }
                current = Stroke(path, paint, RectF(e.x, e.y, e.x, e.y), mutableListOf(floatArrayOf(e.x, e.y)))
                strokes += current!!
            }
            MotionEvent.ACTION_MOVE -> {
                val s = current ?: return true
                for (h in 0 until e.historySize) add(s, e.getHistoricalX(h), e.getHistoricalY(h))
                add(s, e.x, e.y)
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> current = null
        }
        invalidate()
        return true
    }

    private fun add(s: Stroke, x: Float, y: Float) {
        s.path.lineTo(x, y)
        s.bounds.union(x, y)
        s.points += floatArrayOf(x, y)
    }

    private fun eraseAt(x: Float, y: Float) {
        val r = 12 * dp
        val hit = strokes.filter { s ->
            val b = RectF(s.bounds).apply { inset(-r, -r) }
            b.contains(x, y) && s.points.any { p -> (p[0] - x) * (p[0] - x) + (p[1] - y) * (p[1] - y) < r * r }
        }
        if (hit.isNotEmpty()) {
            strokes.removeAll(hit)
            invalidate()
        }
    }
}
