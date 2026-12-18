package de.comatron.copperline

/** The Rust side (crates/copperline-android). */
object Native {
    init {
        System.loadLibrary("copperline_android")
    }

    external fun init(systemDir: String, saveDir: String)

    /** Null on success, else the error text. */
    external fun start(model: String, video: String, content: String?, options: String): String?

    /** Change the disk in DF0 while running. Null on success. */
    external fun setPicture(x: Float, y: Float, w: Float, h: Float)
    external fun setLook(options: String)
    external fun idle(image: String, options: String): String?
    external fun insertDisk(path: String): String?
    /** Netplay as "host" or "guest": the host's invitation code, or "!" and the error text. */
    external fun netplayStart(
        role: String, code: String, model: String, video: String, content: String?,
        options: String, delay: Int, rollback: Int, relayOnly: Boolean,
    ): String

    /** "state|text": 0 none, 1 setting up, 2 playing, 3 failed. */
    external fun netplayStatus(): String
    external fun stop()
    external fun pause(paused: Boolean)
    external fun setSurface(surface: android.view.Surface?)

    /** Joypad as libretro numbers it: 0 B, 1 Y, 2 select, 3 start, 4-7 up/down/left/right, 8 A, 9 X, 10 L, 11 R. */
    external fun setButtons(mask: Int)
    external fun setKey(code: Int, down: Boolean)

    /** Mouse in Amiga units; button 0 left, 1 right, 2 middle. */
    external fun mouseMove(dx: Int, dy: Int)
    external fun mouseStick(x: Int, y: Int)
    external fun mouseButton(button: Int, down: Boolean)
}
