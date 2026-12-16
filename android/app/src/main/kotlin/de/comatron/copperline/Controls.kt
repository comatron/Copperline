package de.comatron.copperline

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent

/** Turns Android key and stick events into the joypad mask and keyboard codes of the core. */
class Controls {
    private var pad = 0
    private val held = HashSet<Int>()
    private var stick = 0
    private var hat = 0
    private var touch = 0

    private fun push() = Native.setButtons(pad or stick or hat or touch)

    /** The on-screen controller. */
    fun touch(mask: Int) {
        touch = mask
        push()
    }

    private fun bit(keyCode: Int): Int = when (keyCode) {
        KeyEvent.KEYCODE_DPAD_UP -> 1 shl 4
        KeyEvent.KEYCODE_DPAD_DOWN -> 1 shl 5
        KeyEvent.KEYCODE_DPAD_LEFT -> 1 shl 6
        KeyEvent.KEYCODE_DPAD_RIGHT -> 1 shl 7
        KeyEvent.KEYCODE_BUTTON_A -> 1 shl 0 // the main fire button
        KeyEvent.KEYCODE_BUTTON_B -> 1 shl 8 // second button
        KeyEvent.KEYCODE_BUTTON_X -> 1 shl 8 // also the second button; Y stays free
        KeyEvent.KEYCODE_BUTTON_L1 -> 1 shl 10
        KeyEvent.KEYCODE_BUTTON_R1 -> 1 shl 11
        KeyEvent.KEYCODE_BUTTON_SELECT -> 1 shl 2
        else -> 0
    }

    private fun isPad(e: KeyEvent) =
        e.source and InputDevice.SOURCE_GAMEPAD == InputDevice.SOURCE_GAMEPAD ||
            e.source and InputDevice.SOURCE_JOYSTICK == InputDevice.SOURCE_JOYSTICK ||
            e.source and InputDevice.SOURCE_DPAD == InputDevice.SOURCE_DPAD

    /** True when the event was a game input and is consumed. */
    fun key(e: KeyEvent): Boolean {
        val down = e.action == KeyEvent.ACTION_DOWN
        if (e.repeatCount > 0) return true
        val b = bit(e.keyCode)
        if (b != 0 && isPad(e)) {
            if (down) held.add(e.keyCode) else held.remove(e.keyCode)
            pad = held.fold(0) { m, k -> m or bit(k) }
            push()
            return true
        }
        val code = keyboardCode(e.keyCode)
        if (code != 0) {
            Native.setKey(code, down)
            return true
        }
        return false
    }

    fun motion(e: MotionEvent): Boolean {
        if (e.source and InputDevice.SOURCE_JOYSTICK != InputDevice.SOURCE_JOYSTICK ||
            e.action != MotionEvent.ACTION_MOVE
        ) return false
        val x = e.getAxisValue(MotionEvent.AXIS_X)
        val y = e.getAxisValue(MotionEvent.AXIS_Y)
        val hx = e.getAxisValue(MotionEvent.AXIS_HAT_X)
        val hy = e.getAxisValue(MotionEvent.AXIS_HAT_Y)
        val dead = 0.35f
        stick = (if (y < -dead) 1 shl 4 else 0) or (if (y > dead) 1 shl 5 else 0) or
            (if (x < -dead) 1 shl 6 else 0) or (if (x > dead) 1 shl 7 else 0)
        hat = (if (hy < -0.5f) 1 shl 4 else 0) or (if (hy > 0.5f) 1 shl 5 else 0) or
            (if (hx < -0.5f) 1 shl 6 else 0) or (if (hx > 0.5f) 1 shl 7 else 0)
        push()
        return true
    }

    fun release() {
        held.clear(); pad = 0; stick = 0; hat = 0; touch = 0
        push()
    }

    private fun keyboardCode(k: Int): Int = when (k) {
        in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 97 + (k - KeyEvent.KEYCODE_A)
        in KeyEvent.KEYCODE_1..KeyEvent.KEYCODE_9 -> 49 + (k - KeyEvent.KEYCODE_1)
        KeyEvent.KEYCODE_0 -> 48
        KeyEvent.KEYCODE_SPACE -> 32
        KeyEvent.KEYCODE_ENTER -> 13
        KeyEvent.KEYCODE_DEL -> 8
        KeyEvent.KEYCODE_TAB -> 9
        KeyEvent.KEYCODE_ESCAPE -> 27
        KeyEvent.KEYCODE_DPAD_UP -> 273
        KeyEvent.KEYCODE_DPAD_DOWN -> 274
        KeyEvent.KEYCODE_DPAD_RIGHT -> 275
        KeyEvent.KEYCODE_DPAD_LEFT -> 276
        in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F10 -> 282 + (k - KeyEvent.KEYCODE_F1)
        KeyEvent.KEYCODE_SHIFT_LEFT -> 304
        KeyEvent.KEYCODE_SHIFT_RIGHT -> 303
        KeyEvent.KEYCODE_CTRL_LEFT -> 306
        KeyEvent.KEYCODE_ALT_LEFT -> 308
        else -> 0
    }
}

/** True when a game controller (Bluetooth, USB or built into a handheld) is connected. */
fun controllerConnected(): Boolean = InputDevice.getDeviceIds().any { id ->
    val d = InputDevice.getDevice(id) ?: return@any false
    // A real pad has face buttons; headsets, pens and keyboards that claim a joystick do not.
    !d.isVirtual && (d.sources and InputDevice.SOURCE_GAMEPAD == InputDevice.SOURCE_GAMEPAD ||
        d.sources and InputDevice.SOURCE_JOYSTICK == InputDevice.SOURCE_JOYSTICK) &&
        d.hasKeys(android.view.KeyEvent.KEYCODE_BUTTON_A)[0]
}
