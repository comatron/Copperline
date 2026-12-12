package de.comatron.copperline

/** The Rust side (crates/copperline-android). */
object Native {
    init {
        System.loadLibrary("copperline_android")
    }

    external fun init(systemDir: String, saveDir: String)

    /** Null on success, else the error text. */
    external fun start(model: String, video: String, content: String?): String?
    external fun stop()
    external fun pause(paused: Boolean)
    external fun setSurface(surface: android.view.Surface?)

    /** Joypad as libretro numbers it: 0 B, 1 Y, 2 select, 3 start, 4-7 up/down/left/right, 8 A, 9 X, 10 L, 11 R. */
    external fun setButtons(mask: Int)
    external fun setKey(code: Int, down: Boolean)
}
