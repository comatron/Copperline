package de.comatron.copperline

import android.app.Activity
import android.content.Context
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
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
 * One screen: the picture, and over it the menu while the machine is not
 * running. The menu is plain Android buttons, so a controller drives it
 * (D-pad moves, A selects, B goes back).
 */
class MainActivity : ComponentActivity() {
    private val controls = Controls()
    private val pointer = Pointer()
    private lateinit var surface: SurfaceView
    private lateinit var menu: LinearLayout
    private lateinit var status: TextView
    private lateinit var machineButton: Button
    private lateinit var videoButton: Button
    private lateinit var resumeButton: Button
    private val prefs by lazy { getSharedPreferences("copperline", Context.MODE_PRIVATE) }
    private var running = false

    private var model: String
        get() = prefs.getString("model", "A500")!!
        set(v) = prefs.edit().putString("model", v).apply()
    private var video: String
        get() = prefs.getString("video", "PAL")!!
        set(v) = prefs.edit().putString("video", v).apply()
    private var disk: String?
        get() = prefs.getString("disk", null)
        set(v) = prefs.edit().putString("disk", v).apply()

    private val systemDir get() = File(filesDir, "system").apply { mkdirs() }
    private val disksDir get() = File(filesDir, "disks").apply { mkdirs() }
    private val saveDir get() = File(filesDir, "saves").apply { mkdirs() }

    private val pickRom = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let {
            val name = if (model == "A1200") "kickstart-a1200.rom" else "kickstart.rom"
            copyTo(it, File(systemDir, name))
            toast("Kickstart gespeichert ($name)")
            refresh()
        }
    }
    private val pickDisk = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let {
            val target = File(disksDir, displayName(it) ?: "disk.adf")
            copyTo(it, target)
            disk = target.absolutePath
            toast("Disk: ${target.name}")
            refresh()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        Native.init(systemDir.absolutePath, saveDir.absolutePath)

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
        surface.isFocusable = true
        surface.isFocusableInTouchMode = true
        surface.setOnTouchListener { _, e -> running && menu.visibility != View.VISIBLE && pointer.touch(e) }
        surface.setOnCapturedPointerListener { _, e -> pointer.captured(e) }
        menu = buildMenu()
        setContentView(FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            addView(surface, FrameLayout.LayoutParams(-1, -1))
            addView(menu, FrameLayout.LayoutParams(-1, -1))
        })
        hideBars()
        refresh()
    }

    private fun buildMenu(): LinearLayout {
        fun button(text: String, click: () -> Unit) = Button(this).apply {
            this.text = text
            isFocusable = true
            setOnClickListener { click() }
        }
        status = TextView(this).apply { setTextColor(Color.WHITE); textSize = 16f }
        machineButton = button("") {
            model = if (model == "A500") "A1200" else "A500"; refresh()
        }
        videoButton = button("") {
            video = if (video == "PAL") "NTSC" else "PAL"; refresh()
        }
        resumeButton = button("Weiter") { resume() }
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(Color.argb(220, 0, 0, 0))
            setPadding(64, 32, 64, 32)
            addView(TextView(context).apply {
                text = "Copperline"; setTextColor(Color.WHITE); textSize = 24f
            })
            addView(status)
            addView(machineButton)
            addView(videoButton)
            addView(button("Kickstart-ROM wählen") { pickRom.launch(arrayOf("*/*")) })
            addView(button("Disk wählen (ADF, IPF, HDF …)") { pickDisk.launch(arrayOf("*/*")) })
            addView(button("Starten") { start() })
            addView(resumeButton)
        }
    }

    private fun refresh() {
        machineButton.text = "Maschine: $model"
        videoButton.text = "Video: $video"
        val rom = File(systemDir, if (model == "A1200") "kickstart-a1200.rom" else "kickstart.rom")
        status.text = "ROM: " + (if (rom.exists()) "ja" else "eingebautes AROS") +
            "   Disk: " + (disk?.let { File(it).name } ?: "keine")
        resumeButton.visibility = if (running) View.VISIBLE else View.GONE
    }

    private fun start() {
        val error = Native.start(model, video, disk)
        if (error != null) {
            toast(error)
            return
        }
        running = true
        Native.pause(false)
        menu.visibility = View.GONE
        hideBars()
        grabMouse()
    }

    private fun resume() {
        Native.pause(false)
        menu.visibility = View.GONE
        hideBars()
        grabMouse()
    }

    /** A connected mouse gets the pointer for itself (relative motion). */
    private fun grabMouse() {
        val hasMouse = android.view.InputDevice.getDeviceIds().any {
            android.view.InputDevice.getDevice(it)?.supportsSource(android.view.InputDevice.SOURCE_MOUSE) == true
        }
        if (hasMouse) {
            surface.requestFocus()
            surface.requestPointerCapture()
        }
    }

    private fun showMenu() {
        controls.release()
        pointer.release()
        surface.releasePointerCapture()
        Native.pause(true)
        refresh()
        menu.visibility = View.VISIBLE
        menu.requestFocus()
    }

    override fun dispatchKeyEvent(e: KeyEvent): Boolean {
        if (running && menu.visibility != View.VISIBLE) {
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
        if (running && menu.visibility != View.VISIBLE) {
            if (e.source and android.view.InputDevice.SOURCE_JOYSTICK == android.view.InputDevice.SOURCE_JOYSTICK &&
                e.actionMasked == MotionEvent.ACTION_MOVE
            ) {
                pointer.stick(e)
                if (controls.motion(e)) return true
            }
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
        if (running && menu.visibility != View.VISIBLE) Native.pause(false)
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
        val base = if (video == "PAL") 50f else 60f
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
