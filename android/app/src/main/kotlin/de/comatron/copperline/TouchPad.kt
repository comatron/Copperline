package de.comatron.copperline

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.view.MotionEvent
import android.view.View
import kotlin.math.hypot
import kotlin.math.min

/** The on-screen joystick: a plain cross, as on a console pad. */
class DpadView(context: Context, private val onMask: (Int) -> Unit) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private var mask = 0

    override fun onDraw(c: Canvas) {
        val cx = width / 2f
        val cy = height / 2f
        val r = min(width, height) / 2f
        val arm = r * 0.34f // half the width of an arm
        fun rect(bit: Int, l: Float, t: Float, rr: Float, b: Float) {
            paint.style = Paint.Style.FILL
            paint.color = if (mask and bit != 0) Color.argb(220, 70, 140, 230) else Color.argb(110, 255, 255, 255)
            c.drawRoundRect(RectF(l, t, rr, b), arm * 0.35f, arm * 0.35f, paint)
        }
        // The centre first, then the four arms over it.
        paint.style = Paint.Style.FILL
        paint.color = Color.argb(110, 255, 255, 255)
        c.drawRoundRect(RectF(cx - arm, cy - arm, cx + arm, cy + arm), arm * 0.2f, arm * 0.2f, paint)
        rect(1 shl 4, cx - arm, cy - r, cx + arm, cy - arm)
        rect(1 shl 5, cx - arm, cy + arm, cx + arm, cy + r)
        rect(1 shl 6, cx - r, cy - arm, cx - arm, cy + arm)
        rect(1 shl 7, cx + arm, cy - arm, cx + r, cy + arm)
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
