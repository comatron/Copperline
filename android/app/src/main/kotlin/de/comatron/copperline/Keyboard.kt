package de.comatron.copperline

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.os.Handler
import android.os.Looper
import android.view.MotionEvent
import android.view.View

/** One key: the label, the core's key code, its width in key units, and whether a tap latches it (Shift, Ctrl, …). */
class Key(val label: String, val code: Int, val width: Float = 1f, val latch: Boolean = false)

/** The Amiga keyboard, split in two halves (left and right) for landscape and joined for portrait. */
object KeyLayout {
    private fun k(c: Char, w: Float = 1f) = Key(c.toString().uppercase(), c.code, w)
    private fun f(n: Int) = Key("F$n", 281 + n)

    val left: List<List<Key>> = listOf(
        listOf(Key("Esc", 27)) + (1..5).map { f(it) },
        listOf(k('`')) + "123456".map { k(it) },
        listOf(Key("Tab", 9, 1.5f)) + "qwert".map { k(it) },
        listOf(Key("Ctrl", 306, 1.5f, true)) + "asdfg".map { k(it) },
        listOf(Key("⇧", 304, 2f, true)) + "zxcvb".map { k(it) },
        listOf(Key("Alt", 308, 1.3f, true), Key("Ami", 310, 1.3f, true), Key("Leertaste", 32, 3.4f)),
    )

    val right: List<List<Key>> = listOf(
        (6..10).map { f(it) } + listOf(Key("Del", 127), Key("Help", 315)),
        "7890-=\\".map { k(it) } + Key("⌫", 8, 1.5f),
        "yuiop[]".map { k(it) } + Key("Return", 13, 1.5f),
        "hjkl;'".map { k(it) },
        "nm,./".map { k(it) } + listOf(Key("⇧", 303, 1.7f, true), Key("↑", 273)),
        listOf(Key("Leertaste", 32, 3f), Key("Ami", 309, 1.2f, true), Key("Alt", 307, 1.2f, true),
            Key("←", 276), Key("↓", 274), Key("→", 275)),
    )

    val full: List<List<Key>> = left.zip(right) { a, b -> a + b }
}

class KeyboardView(context: Context, private val rows: List<List<Key>>) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val keys = ArrayList<Pair<RectF, Key>>()
    private val down = HashMap<Int, Key>()
    private val since = HashMap<Int, Long>()
    private val latched = HashSet<Int>()
    private val handler = Handler(Looper.getMainLooper())

    override fun onSizeChanged(w: Int, h: Int, ow: Int, oh: Int) {
        keys.clear()
        val gap = 3f * resources.displayMetrics.density
        val rowH = h / rows.size.toFloat()
        rows.forEachIndexed { r, row ->
            val total = row.sumOf { it.width.toDouble() }.toFloat()
            var x = 0f
            for (key in row) {
                val kw = w * key.width / total
                keys.add(RectF(x + gap, r * rowH + gap, x + kw - gap, (r + 1) * rowH - gap) to key)
                x += kw
            }
        }
    }

    override fun onDraw(c: Canvas) {
        val pressed = down.values.map { it.code }.toSet()
        for ((rect, key) in keys) {
            val on = key.code in pressed || key.code in latched
            paint.style = Paint.Style.FILL
            paint.color = if (on) Color.argb(220, 70, 140, 230) else Color.argb(185, 38, 38, 42)
            c.drawRoundRect(rect, 12f, 12f, paint)
            paint.color = Color.WHITE
            paint.textAlign = Paint.Align.CENTER
            paint.textSize = minOf(rect.height() * 0.42f, rect.width() * 0.62f).coerceAtLeast(18f)
            if (key.label.length > 3) paint.textSize *= 0.65f
            c.drawText(key.label, rect.centerX(), rect.centerY() + paint.textSize * 0.35f, paint)
        }
    }

    private fun hit(x: Float, y: Float): Key? = keys.firstOrNull { it.first.contains(x, y) }?.second

    private fun press(key: Key, id: Int) {
        if (key.latch) {
            if (!latched.remove(key.code)) latched.add(key.code)
            Native.setKey(key.code, key.code in latched)
        } else {
            down[id] = key
            since[id] = System.currentTimeMillis()
            Native.setKey(key.code, true)
        }
    }

    private fun release(id: Int) {
        val key = down.remove(id) ?: return
        // The machine looks at the keys once a frame: hold at least a few.
        val held = System.currentTimeMillis() - (since.remove(id) ?: 0L)
        handler.postDelayed({ Native.setKey(key.code, false) }, (70 - held).coerceAtLeast(0))
    }

    override fun onTouchEvent(e: MotionEvent): Boolean {
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val i = e.actionIndex
                hit(e.getX(i), e.getY(i))?.let { press(it, e.getPointerId(i)) }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP ->
                release(e.getPointerId(e.actionIndex))
            MotionEvent.ACTION_CANCEL -> down.keys.toList().forEach { release(it) }
        }
        invalidate()
        return true
    }

    fun releaseAll() {
        down.keys.toList().forEach { release(it) }
        for (code in latched) Native.setKey(code, false)
        latched.clear()
        invalidate()
    }
}
