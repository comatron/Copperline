package de.comatron.copperline

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.view.MotionEvent
import android.view.View
import kotlin.math.hypot
import kotlin.math.min

/** The on-screen joystick: a plain cross, as on a console pad. */
class DpadView(context: Context, private val onMask: (Int) -> Unit) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private var mask = 0

    private val path = Path()

    override fun onDraw(c: Canvas) {
        val cx = width / 2f
        val cy = height / 2f
        val r = min(width, height) / 2f * 0.96f
        val arm = r * 0.36f // half the width of an arm
        val round = arm * 0.55f
        fun cross(grow: Float, color: Int) {
            paint.style = Paint.Style.FILL
            paint.color = color
            c.drawRoundRect(RectF(cx - arm - grow, cy - r - grow, cx + arm + grow, cy + r + grow), round, round, paint)
            c.drawRoundRect(RectF(cx - r - grow, cy - arm - grow, cx + r + grow, cy + arm + grow), round, round, paint)
        }
        // A thin light edge so the black cross stands out on dark rooms, then the cross itself.
        cross(r * 0.025f, Color.argb(130, 255, 255, 255))
        cross(0f, Color.argb(235, 0, 0, 0))
        // The pressed direction lights up.
        fun lit(bit: Int, l: Float, t: Float, rr: Float, b: Float) {
            if (mask and bit == 0) return
            paint.color = Color.argb(200, 70, 140, 230)
            c.drawRoundRect(RectF(l, t, rr, b), round, round, paint)
        }
        lit(1 shl 4, cx - arm, cy - r, cx + arm, cy - arm * 0.2f)
        lit(1 shl 5, cx - arm, cy + arm * 0.2f, cx + arm, cy + r)
        lit(1 shl 6, cx - r, cy - arm, cx - arm * 0.2f, cy + arm)
        lit(1 shl 7, cx + arm * 0.2f, cy - arm, cx + r, cy + arm)
        // White triangles, one per arm, and the round centre.
        val tip = r * 0.80f
        val back = r * 0.52f
        val half = arm * 0.52f
        paint.style = Paint.Style.FILL
        paint.color = Color.WHITE
        fun triangle(x1: Float, y1: Float, x2: Float, y2: Float, x3: Float, y3: Float) {
            path.reset()
            path.moveTo(x1, y1); path.lineTo(x2, y2); path.lineTo(x3, y3); path.close()
            c.drawPath(path, paint)
        }
        triangle(cx, cy - tip, cx - half, cy - back, cx + half, cy - back)
        triangle(cx, cy + tip, cx - half, cy + back, cx + half, cy + back)
        triangle(cx - tip, cy, cx - back, cy - half, cx - back, cy + half)
        triangle(cx + tip, cy, cx + back, cy - half, cx + back, cy + half)
        c.drawCircle(cx, cy, r * 0.17f, paint)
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

    /** Landscape: "2" above "1", in a column. Portrait: the two sit diagonally. */
    var stacked = false

    private fun centre(second: Boolean): Pair<Float, Float> = when {
        stacked -> width * 0.5f to if (second) height * 0.27f else height * 0.73f
        second -> width * 0.30f to height * 0.30f
        else -> width * 0.70f to height * 0.68f
    }

    private fun radius() = if (stacked) min(width * 0.46f, height * 0.21f) else min(width, height) * 0.27f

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
