package de.comatron.copperline

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.view.MotionEvent
import android.view.View
import kotlin.math.hypot
import kotlin.math.min

/** The on-screen joystick: a cross for the direction. */
class DpadView(context: Context, private val onMask: (Int) -> Unit) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private var mask = 0

    override fun onDraw(c: Canvas) {
        val cx = width / 2f
        val cy = height / 2f
        val r = min(width, height) / 2f
        paint.style = Paint.Style.FILL
        paint.color = Color.argb(70, 255, 255, 255)
        c.drawCircle(cx, cy, r, paint)
        fun arrow(bit: Int, dx: Float, dy: Float) {
            val on = mask and bit != 0
            paint.color = if (on) Color.argb(230, 70, 140, 230) else Color.argb(150, 255, 255, 255)
            val path = Path()
            val a = r * 0.55f
            val b = r * 0.22f
            val px = -dy
            val py = dx
            path.moveTo(cx + dx * a, cy + dy * a)
            path.lineTo(cx + dx * (a - r * 0.3f) + px * b, cy + dy * (a - r * 0.3f) + py * b)
            path.lineTo(cx + dx * (a - r * 0.3f) - px * b, cy + dy * (a - r * 0.3f) - py * b)
            path.close()
            c.drawPath(path, paint)
        }
        arrow(1 shl 4, 0f, -1f)
        arrow(1 shl 5, 0f, 1f)
        arrow(1 shl 6, -1f, 0f)
        arrow(1 shl 7, 1f, 0f)
    }

    override fun onTouchEvent(e: MotionEvent): Boolean {
        val next = when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE -> {
                val dx = e.x - width / 2f
                val dy = e.y - height / 2f
                val d = hypot(dx, dy)
                if (d < min(width, height) * 0.08f) 0 else {
                    val ax = dx / d
                    val ay = dy / d
                    (if (ay < -0.38f) 1 shl 4 else 0) or (if (ay > 0.38f) 1 shl 5 else 0) or
                        (if (ax < -0.38f) 1 shl 6 else 0) or (if (ax > 0.38f) 1 shl 7 else 0)
                }
            }
            else -> 0
        }
        if (next != mask) {
            mask = next
            onMask(mask)
            invalidate()
        }
        return true
    }
}

/** The two fire buttons: the main one (bit 0) and the second one (bit 8). */
class FireView(context: Context, private val onMask: (Int) -> Unit) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private var mask = 0

    private fun centre(second: Boolean): Pair<Float, Float> =
        if (second) width * 0.30f to height * 0.30f else width * 0.70f to height * 0.68f

    private fun radius() = min(width, height) * 0.27f

    override fun onDraw(c: Canvas) {
        for (second in listOf(false, true)) {
            val (x, y) = centre(second)
            val on = mask and (if (second) 1 shl 8 else 1) != 0
            paint.style = Paint.Style.FILL
            paint.color = if (on) Color.argb(230, 70, 140, 230) else Color.argb(90, 255, 255, 255)
            c.drawCircle(x, y, radius(), paint)
            paint.color = Color.WHITE
            paint.textAlign = Paint.Align.CENTER
            paint.textSize = radius() * 0.8f
            c.drawText(if (second) "2" else "1", x, y + radius() * 0.28f, paint)
        }
    }

    override fun onTouchEvent(e: MotionEvent): Boolean {
        var next = 0
        if (e.actionMasked != MotionEvent.ACTION_UP && e.actionMasked != MotionEvent.ACTION_CANCEL) {
            for (i in 0 until e.pointerCount) {
                if (e.actionMasked == MotionEvent.ACTION_POINTER_UP && i == e.actionIndex) continue
                for (second in listOf(false, true)) {
                    val (x, y) = centre(second)
                    if (hypot(e.getX(i) - x, e.getY(i) - y) < radius() * 1.35f) {
                        next = next or (if (second) 1 shl 8 else 1)
                    }
                }
            }
        }
        if (next != mask) {
            mask = next
            onMask(mask)
            invalidate()
        }
        return true
    }
}
