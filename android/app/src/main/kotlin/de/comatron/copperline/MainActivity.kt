package de.comatron.copperline

import android.content.Context
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import java.io.File

/**
 * The picture, with over it: the three-dot menu (keyboard, disk, touch
 * controller, settings), the on-screen keyboard and controller, the start
 * menu and the settings. Menus are plain Android views, so a controller
 * drives them (D-pad moves, A selects, B goes back).
 */
class MainActivity : ComponentActivity() {
    private val controls = Controls()
    private val pointer = Pointer()
    private val prefs by lazy { getSharedPreferences("copperline", Context.MODE_PRIVATE) }

    private lateinit var root: FrameLayout
    private lateinit var surface: SurfaceView
    private lateinit var touchLayer: View
    private lateinit var keyLeft: KeyboardView
    private lateinit var keyRight: KeyboardView
    private lateinit var keyFull: KeyboardView
    private lateinit var dpad: DpadView
    private lateinit var fire: FireView
    private lateinit var overflow: LinearLayout
    private lateinit var overflowItems: LinearLayout
    private lateinit var menu: LinearLayout
    private lateinit var status: TextView
    private lateinit var resumeButton: Button
    private lateinit var settingsView: SettingsView

    private var running = false
    private var keyboardOn = false
    private var touchOn = false
    private var portrait = false
    private var padMask = 0
    private var fireMask = 0
    private var lastW = 0
    private var lastH = 0

    private fun setting(key: String): String {
        val all = Settings.machine + Settings.input
        return Settings.get(prefs, all.first { it.key == key })
    }

    private var disk: String?
        get() = prefs.getString("disk", null)
        set(v) = prefs.edit().putString("disk", v).apply()

    private val systemDir get() = File(filesDir, "system").apply { mkdirs() }
    private val disksDir get() = File(filesDir, "disks").apply { mkdirs() }
    private val saveDir get() = File(filesDir, "saves").apply { mkdirs() }

    private val pickRom = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let {
            val name = if (setting("model") == "A1200") "kickstart-a1200.rom" else "kickstart.rom"
            copyTo(it, File(systemDir, name))
            toast("Kickstart gespeichert ($name). Gilt beim nächsten Start der Maschine.")
            refresh()
        }
    }
    private val pickDisk = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let {
            val target = File(disksDir, displayName(it) ?: "disk.adf")
            copyTo(it, target)
            disk = target.absolutePath
            if (running) {
                Native.insertDisk(target.absolutePath)?.let { e -> toast(e) } ?: toast("Disk: ${target.name}")
            } else {
                toast("Disk: ${target.name}")
            }
            refresh()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        Native.init(systemDir.absolutePath, saveDir.absolutePath)
        touchOn = setting("touchpad") == "1"
        pointer.gain = setting("speed").toFloat()

        surface = SurfaceView(this)
        surface.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(h: SurfaceHolder) {
                Native.setSurface(h.surface)
                preferHighRefresh(h)
            }
            override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, hh: Int) {
                Native.setSurface(h.surface)
            }
            override fun surfaceDestroyed(h: SurfaceHolder) {
                Native.setSurface(null)
            }
        })
        touchLayer = View(this).apply {
            isFocusable = true
            isFocusableInTouchMode = true
            setOnTouchListener { _, e -> gameActive() && pointer.touch(e) }
            setOnCapturedPointerListener { _, e -> pointer.captured(e) }
        }
        keyLeft = KeyboardView(this, KeyLayout.left)
        keyRight = KeyboardView(this, KeyLayout.right)
        keyFull = KeyboardView(this, KeyLayout.full)
        dpad = DpadView(this) { padMask = it; controls.touch(padMask or fireMask) }
        fire = FireView(this) { fireMask = it; controls.touch(padMask or fireMask) }
        overflow = buildOverflow()
        menu = buildMenu()
        settingsView = SettingsView(this, prefs, { applySettings() }, { pickRom.launch(arrayOf("*/*")) }, { closeSettings() })
        settingsView.visibility = View.GONE

        root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            for (v in listOf(surface, touchLayer, keyLeft, keyRight, keyFull, dpad, fire, overflow, menu, settingsView)) {
                addView(v, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
            }
            addOnLayoutChangeListener { _, l, t, r, b, _, _, _, _ ->
                if (r - l != lastW || b - t != lastH) {
                    lastW = r - l
                    lastH = b - t
                    post { relayout(lastW, lastH) }
                }
            }
        }
        setContentView(root)
        hideBars()
        refresh()
        applyVisibility()
    }

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()

    private fun gameActive() =
        running && menu.visibility != View.VISIBLE && settingsView.visibility != View.VISIBLE

    // ---------------------------------------------------------------- layout

    private fun relayout(w: Int, h: Int) {
        portrait = h > w
        val pictureH = if (portrait) w * 3 / 4 else h
        surface.layoutParams = FrameLayout.LayoutParams(MATCH_PARENT, pictureH, Gravity.TOP)
        val below = h - pictureH
        if (portrait) {
            keyFull.layoutParams = FrameLayout.LayoutParams(MATCH_PARENT, minOf(below, (w * 0.62f).toInt()), Gravity.BOTTOM)
        } else {
            val kw = (w * 0.26f).toInt()
            val kh = (h * 0.78f).toInt()
            keyLeft.layoutParams = FrameLayout.LayoutParams(kw, kh, Gravity.BOTTOM or Gravity.START)
            keyRight.layoutParams = FrameLayout.LayoutParams(kw, kh, Gravity.BOTTOM or Gravity.END)
        }
        val pad = if (portrait) minOf((below * 0.9f).toInt(), (w * 0.46f).toInt()) else (h * 0.42f).toInt()
        dpad.layoutParams = FrameLayout.LayoutParams(pad, pad, Gravity.BOTTOM or Gravity.START).apply {
            setMargins(dp(16), dp(16), dp(16), dp(16))
        }
        fire.layoutParams = FrameLayout.LayoutParams(pad, pad, Gravity.BOTTOM or Gravity.END).apply {
            setMargins(dp(16), dp(16), dp(16), dp(16))
        }
        overflow.layoutParams = FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.TOP or Gravity.END).apply {
            setMargins(dp(8), dp(8), dp(8), dp(8))
        }
        applyVisibility()
    }

    private fun applyVisibility() {
        keyFull.visibility = if (keyboardOn && portrait) View.VISIBLE else View.GONE
        keyLeft.visibility = if (keyboardOn && !portrait) View.VISIBLE else View.GONE
        keyRight.visibility = if (keyboardOn && !portrait) View.VISIBLE else View.GONE
        val pads = touchOn && !keyboardOn && gameActive()
        dpad.visibility = if (pads) View.VISIBLE else View.GONE
        fire.visibility = if (pads) View.VISIBLE else View.GONE
        overflow.visibility = if (gameActive()) View.VISIBLE else View.GONE
        if (!keyboardOn) {
            keyLeft.releaseAll(); keyRight.releaseAll(); keyFull.releaseAll()
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        hideBars()
    }

    // ------------------------------------------------------------- the menus

    private fun circle(glyph: String, click: () -> Unit) = TextView(this).apply {
        text = glyph
        textSize = 22f
        gravity = Gravity.CENTER
        setTextColor(Color.WHITE)
        background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(Color.argb(150, 20, 20, 24))
        }
        layoutParams = LinearLayout.LayoutParams(dp(48), dp(48)).apply { topMargin = dp(6) }
        isFocusable = true
        setOnClickListener { click() }
    }

    /** The three dots at the top right; they unfold the icons under them. */
    private fun buildOverflow(): LinearLayout {
        overflowItems = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            addView(circle("⌨") { keyboardOn = !keyboardOn; applyVisibility(); fold() })
            addView(circle("💾") { fold(); pickDisk.launch(arrayOf("*/*")) })
            addView(circle("🎮") { touchOn = !touchOn; applyVisibility(); fold() })
            addView(circle("⚙") { fold(); openSettings() })
            addView(circle("☰") { fold(); showMenu() })
        }
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.END
            addView(circle("⋮") {
                overflowItems.visibility = if (overflowItems.visibility == View.VISIBLE) View.GONE else View.VISIBLE
            })
            addView(overflowItems)
        }
    }

    private fun fold() {
        overflowItems.visibility = View.GONE
    }

    private fun buildMenu(): LinearLayout {
        fun button(text: String, click: () -> Unit) = Button(this).apply {
            this.text = text
            isFocusable = true
            setOnClickListener { click() }
        }
        status = TextView(this).apply { setTextColor(Color.WHITE); textSize = 16f }
        resumeButton = button("Weiter") { resume() }
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(Color.argb(235, 0, 0, 0))
            setPadding(64, 32, 64, 32)
            addView(TextView(context).apply {
                text = "Copperline"; setTextColor(Color.WHITE); textSize = 24f
            })
            addView(status)
            addView(resumeButton)
            addView(button("Disk wählen (ADF, IPF, HDF …)") { pickDisk.launch(arrayOf("*/*")) })
            addView(button("Einstellungen") { openSettings() })
            addView(button(if (running) "Neu starten" else "Starten") { start() })
        }
    }

    private fun refresh() {
        val model = setting("model")
        val rom = File(systemDir, if (model == "A1200") "kickstart-a1200.rom" else "kickstart.rom")
        status.text = "$model ${setting("video")}   ROM: " + (if (rom.exists()) "ja" else "eingebautes AROS") +
            "\nDisk: " + (disk?.let { File(it).name } ?: "keine")
        resumeButton.visibility = if (running) View.VISIBLE else View.GONE
        (menu.getChildAt(menu.childCount - 1) as? Button)?.text = if (running) "Neu starten" else "Starten"
    }

    private fun openSettings() {
        controls.release(); pointer.release()
        if (running) Native.pause(true)
        settingsView.visibility = View.VISIBLE
        settingsView.requestFocus()
        applyVisibility()
    }

    private fun closeSettings() {
        settingsView.visibility = View.GONE
        if (running && menu.visibility != View.VISIBLE) {
            Native.pause(false)
            grabMouse()
        }
        refresh()
        applyVisibility()
    }

    private fun applySettings() {
        settingsView.visibility = View.GONE
        start()
    }

    // --------------------------------------------------------------- running

    private fun start() {
        pointer.gain = setting("speed").toFloat()
        Native.stop()
        val error = Native.start(setting("model"), setting("video"), disk, Settings.options(prefs))
        if (error != null) {
            running = false
            toast(error)
            refresh()
            return
        }
        running = true
        Native.pause(false)
        menu.visibility = View.GONE
        hideBars()
        grabMouse()
        refresh()
        applyVisibility()
    }

    private fun resume() {
        Native.pause(false)
        menu.visibility = View.GONE
        hideBars()
        grabMouse()
        applyVisibility()
    }

    private fun showMenu() {
        controls.release()
        pointer.release()
        touchLayer.releasePointerCapture()
        Native.pause(true)
        refresh()
        menu.visibility = View.VISIBLE
        menu.requestFocus()
        applyVisibility()
    }

    /** A connected mouse gets the pointer for itself (relative motion). */
    private fun grabMouse() {
        val hasMouse = InputDevice.getDeviceIds().any {
            InputDevice.getDevice(it)?.supportsSource(InputDevice.SOURCE_MOUSE) == true
        }
        if (hasMouse) {
            touchLayer.requestFocus()
            touchLayer.requestPointerCapture()
        }
    }

    override fun dispatchKeyEvent(e: KeyEvent): Boolean {
        val back = e.keyCode == KeyEvent.KEYCODE_BACK || e.keyCode == KeyEvent.KEYCODE_BUTTON_B
        if (settingsView.visibility == View.VISIBLE) {
            if (back) {
                if (e.action == KeyEvent.ACTION_UP) closeSettings()
                return true
            }
            return super.dispatchKeyEvent(e)
        }
        if (gameActive()) {
            if (e.keyCode == KeyEvent.KEYCODE_BUTTON_START || e.keyCode == KeyEvent.KEYCODE_BACK ||
                e.keyCode == KeyEvent.KEYCODE_BUTTON_MODE
            ) {
                if (e.action == KeyEvent.ACTION_UP) showMenu()
                return true
            }
            if (pointer.trigger(e.keyCode, e.action == KeyEvent.ACTION_DOWN)) return true
            if (controls.key(e)) return true
        } else if (running && menu.visibility == View.VISIBLE &&
            (e.keyCode == KeyEvent.KEYCODE_BUTTON_START || e.keyCode == KeyEvent.KEYCODE_BUTTON_B)
        ) {
            if (e.action == KeyEvent.ACTION_UP) resume()
            return true
        }
        return super.dispatchKeyEvent(e)
    }

    override fun dispatchGenericMotionEvent(e: MotionEvent): Boolean {
        if (gameActive() && e.source and InputDevice.SOURCE_JOYSTICK == InputDevice.SOURCE_JOYSTICK &&
            e.actionMasked == MotionEvent.ACTION_MOVE
        ) {
            pointer.stick(e)
            if (controls.motion(e)) return true
        }
        return super.dispatchGenericMotionEvent(e)
    }

    override fun onPause() {
        super.onPause()
        if (running) Native.pause(true)
        controls.release()
        pointer.release()
    }

    override fun onResume() {
        super.onResume()
        hideBars()
        if (gameActive()) Native.pause(false)
    }

    override fun onDestroy() {
        Native.stop()
        super.onDestroy()
    }

    private fun hideBars() {
        @Suppress("DEPRECATION")
        window.decorView.systemUiVisibility = View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or
            View.SYSTEM_UI_FLAG_FULLSCREEN or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION or
            View.SYSTEM_UI_FLAG_LAYOUT_STABLE or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN or
            View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
    }

    /**
     * Ask for the display mode that suits the machine: a whole multiple of
     * its frame rate (100/150/200 Hz for PAL, 120/180/240 for NTSC), the
     * lowest of those of at least 100 Hz. Android 11 and later also get the
     * rate on the surface, which lets the system switch seamlessly.
     */
    private fun preferHighRefresh(h: SurfaceHolder) {
        val display = display ?: return
        val base = if (setting("video") == "PAL") 50f else 60f
        val current = display.mode
        val best = display.supportedModes
            .filter { it.physicalWidth == current.physicalWidth && it.physicalHeight == current.physicalHeight }
            .filter { m -> m.refreshRate >= 99f && Math.abs(m.refreshRate / base - Math.round(m.refreshRate / base)) < 0.02f }
            .minByOrNull { it.refreshRate }
            ?: return
        window.attributes = window.attributes.also { it.preferredDisplayModeId = best.modeId }
        if (Build.VERSION.SDK_INT >= 30) {
            h.surface.setFrameRate(best.refreshRate, android.view.Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
        }
    }

    private fun displayName(uri: Uri): String? =
        contentResolver.query(uri, null, null, null, null)?.use { c ->
            val i = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            if (c.moveToFirst() && i >= 0) c.getString(i)?.replace(Regex("[^A-Za-z0-9._ -]"), "_") else null
        }

    private fun copyTo(uri: Uri, target: File) {
        contentResolver.openInputStream(uri)?.use { input ->
            target.outputStream().use { input.copyTo(it) }
        }
    }

    private fun toast(text: String) = Toast.makeText(this, text, Toast.LENGTH_LONG).show()
}
