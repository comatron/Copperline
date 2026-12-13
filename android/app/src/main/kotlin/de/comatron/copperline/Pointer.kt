package de.comatron.copperline

import android.os.Handler
import android.os.Looper
import android.view.InputDevice
import android.view.MotionEvent
import kotlin.math.abs

/**
 * The mouse. Three ways in: the touch screen as a trackpad (drag moves, tap
 * is the left button, two-finger tap the right one, holding still then
 * dragging holds the left button), a real mouse with captured pointer, and
 * the right stick of a controller with the shoulder triggers as buttons.
 */
class Pointer {
    private val handler = Handler(Looper.getMainLooper())
    private var lastX = 0f
    private var lastY = 0f
    private var startX = 0f
    private var startY = 0f
    private var downAt = 0L
    private var moved = false
    private var holding = false
    private var maxPointers = 0
    private var buttons = 0
    private val holdLeft = Runnable {
        if (!moved) {
            holding = true
            Native.mouseButton(0, true)
        }
    }

    private fun move(dx: Float, dy: Float, gain: Float) {
        Native.mouseMove((dx * gain).toInt(), (dy * gain).toInt())
    }

    /** The touch screen as a trackpad. */
    fun touch(e: MotionEvent): Boolean {
        if (e.source and InputDevice.SOURCE_MOUSE == InputDevice.SOURCE_MOUSE) return false
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                lastX = e.x; lastY = e.y; startX = e.x; startY = e.y
                downAt = e.eventTime; moved = false; holding = false; maxPointers = 1
                handler.postDelayed(holdLeft, 450)
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                maxPointers = maxOf(maxPointers, e.pointerCount)
                handler.removeCallbacks(holdLeft)
                lastX = e.x; lastY = e.y
            }
            MotionEvent.ACTION_MOVE -> {
                if (abs(e.x - startX) + abs(e.y - startY) > 14f) moved = true
                if (moved && !holding) handler.removeCallbacks(holdLeft)
                move(e.x - lastX, e.y - lastY, TOUCH_GAIN)
                lastX = e.x; lastY = e.y
            }
            MotionEvent.ACTION_UP -> {
                handler.removeCallbacks(holdLeft)
                if (holding) {
                    Native.mouseButton(0, false)
                } else if (!moved && e.eventTime - downAt < 300) {
                    val button = if (maxPointers >= 2) 1 else 0
                    Native.mouseButton(button, true)
                    handler.postDelayed({ Native.mouseButton(button, false) }, 60)
                }
            }
            MotionEvent.ACTION_CANCEL -> {
                handler.removeCallbacks(holdLeft)
                if (holding) Native.mouseButton(0, false)
            }
        }
        return true
    }

    /** A real mouse with the pointer captured: relative motion and buttons. */
    fun captured(e: MotionEvent): Boolean {
        if (e.source and InputDevice.SOURCE_MOUSE_RELATIVE == 0 &&
            e.source and InputDevice.SOURCE_MOUSE == 0
        ) return false
        if (e.actionMasked == MotionEvent.ACTION_MOVE || e.actionMasked == MotionEvent.ACTION_HOVER_MOVE) {
            move(e.x, e.y, MOUSE_GAIN)
        }
        val now = e.buttonState
        for ((bit, button) in listOf(
            MotionEvent.BUTTON_PRIMARY to 0,
            MotionEvent.BUTTON_SECONDARY to 1,
            MotionEvent.BUTTON_TERTIARY to 2,
        )) {
            val was = buttons and bit != 0
            val is_ = now and bit != 0
            if (was != is_) Native.mouseButton(button, is_)
        }
        buttons = now
        return true
    }

    /** Right stick of a controller. */
    fun stick(e: MotionEvent): Boolean {
        fun curve(v: Float): Int {
            val d = if (abs(v) < 0.15f) 0f else v
            return (d * abs(d) * 1000f).toInt()
        }
        Native.mouseStick(
            curve(e.getAxisValue(MotionEvent.AXIS_Z)),
            curve(e.getAxisValue(MotionEvent.AXIS_RZ)),
        )
        return true
    }

    /** L2 and R2 as the mouse buttons. */
    fun trigger(keyCode: Int, down: Boolean): Boolean = when (keyCode) {
        android.view.KeyEvent.KEYCODE_BUTTON_L2 -> { Native.mouseButton(0, down); true }
        android.view.KeyEvent.KEYCODE_BUTTON_R2 -> { Native.mouseButton(1, down); true }
        else -> false
    }

    fun release() {
        handler.removeCallbacks(holdLeft)
        for (b in 0..2) Native.mouseButton(b, false)
        Native.mouseStick(0, 0)
        buttons = 0
    }

    private companion object {
        const val TOUCH_GAIN = 0.7f
        const val MOUSE_GAIN = 0.8f
    }
}
