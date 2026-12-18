package de.comatron.copperline

import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.widget.EditText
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
 * settings. Menus are plain Android views, so a controller
 * drives them (D-pad moves, A selects, B goes back).
 */
class MainActivity : ComponentActivity() {
    private val controls = Controls()
    private val pointer = Pointer()
    private val prefs by lazy { getSharedPreferences("copperline", Context.MODE_PRIVATE) }

    private lateinit var root: FrameLayout
    private lateinit var surface: SurfaceView
    private lateinit var touchLayer: View
    private lateinit var keyFull: KeyboardView
    private lateinit var dpad: DpadView
    private lateinit var fire: FireView
    private lateinit var overflow: LinearLayout
    private lateinit var overflowItems: LinearLayout
    private lateinit var dotsButton: View
    private lateinit var settingsView: SettingsView

    private var running = false
    private var keyboardOn = false
    private var touchOn = false
    private var portrait = false
    /** The look (scene, backdrop) the renderer has now; it changes with the screen's shape. */
    private var appliedLook = ""
    private var padMask = 0
    private var fireMask = 0
    /** No Kickstart ROM yet: the monitor shows the "insert Kickstart" screen. */
    private var waitingKick = false

    /** A netplay session is on; its status line sits at the top of the screen. */
    private var netplayOn = false
    private lateinit var netStatus: TextView
    private val netHandler = Handler(Looper.getMainLooper())
    private var lastW = 0
    private var lastH = 0

    private fun setting(key: String): String {
        val all = Settings.machine + Settings.look + Settings.input
        return Settings.get(prefs, all.first { it.key == key })
    }

    private var disk: String?
        get() = prefs.getString("disk", null)
        set(v) = prefs.edit().putString("disk", v).apply()

    private val systemDir get() = File(filesDir, "system").apply { mkdirs() }
    private val disksDir get() = File(filesDir, "disks").apply { mkdirs() }
    /** The core's options; adds the bundled A500 floppy sounds when switched on (A500 only). */
    /** The bundled artwork, unpacked once. */
    private fun scenesDir(): File {
        val dir = File(filesDir, "scenes").apply { mkdirs() }
        for (name in assets.list("scenes").orEmpty()) {
            val f = File(dir, name)
            if (!f.isFile) assets.open("scenes/$name").use { i -> f.outputStream().use { o -> i.copyTo(o) } }
        }
        return dir
    }


    private fun screenW() = if (lastW > 0) lastW else resources.displayMetrics.widthPixels
    private fun screenH() = if (lastH > 0) lastH else resources.displayMetrics.heightPixels

    /** A 4:3-ish screen (a handheld): the picture fills it, no artwork around it. */
    private fun handheld(): Boolean {
        val w = screenW()
        val h = screenH()
        return maxOf(w, h).toFloat() / minOf(w, h) < 1.5f
    }

    /** Which artwork fits the screen: none on a handheld, the stars in portrait, the choice in landscape. */
    private fun lookKey(): String = when {
        handheld() -> "none"
        screenH() > screenW() -> "stars"
        else -> setting("scene").takeIf { it in listOf("a500", "stars", "none") } ?: "c1084"
    }

    /** The artwork options for the renderer (scene=, bd=). */
    private fun lookOptions(): List<String> {
        val dir = scenesDir()
        val out = ArrayList<String>()
        when (lookKey()) {
            "c1084" -> {
                out.add("scene=${File(dir, "c1084.png").absolutePath}")
                out.add("bd=${File(dir, "backdrop-cabin-bright.wgsl").absolutePath}")
            }
            "a500" -> File(dir, "a500.png").takeIf { it.isFile }?.let { out.add("scene=${it.absolutePath}") }
            "stars" -> out.add("bd=${File(dir, "backdrop-stars.wgsl").absolutePath}")
        }
        return out
    }

    private fun lookString(): String =
        (lookOptions() + Settings.options(prefs).split(";").filter { it.startsWith("crt=") }).joinToString(";")

    private fun hasKickstart(): Boolean {
        val model = setting("model").lowercase()
        return File(systemDir, "kickstart-$model.rom").isFile || File(systemDir, "kickstart.rom").isFile
    }

    private fun machineOptions(): String {
        val out = ArrayList<String>()
        Settings.options(prefs).takeIf { it.isNotEmpty() }?.let { out.add(it) }
        out.addAll(lookOptions())
        if (setting("model") == "A500" && setting("fs") == "1") {
            val dir = File(filesDir, "floppy").apply { mkdirs() }
            for (name in assets.list("floppy/A500").orEmpty()) {
                val f = File(dir, name)
                if (!f.isFile) assets.open("floppy/A500/$name").use { i -> f.outputStream().use { o -> i.copyTo(o) } }
            }
            out.add("fs=${File(dir, "A500").absolutePath}")
        }
        return out.joinToString(";")
    }
    private val saveDir get() = File(filesDir, "saves").apply { mkdirs() }

    private val pickRom = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let {
            val name = if (setting("model") == "A1200") "kickstart-a1200.rom" else "kickstart.rom"
            copyTo(it, File(systemDir, name))
            if (waitingKick) {
                start()
            } else {
                toast("Kickstart gespeichert ($name). Gilt beim nächsten Start der Maschine.")
            }
        }
    }
    private val pickDisk = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let {
            val picked = displayName(it) ?: "disk.adf"
            if (picked.endsWith(".ipf", ignoreCase = true)) {
                toast("IPF wird auf Android noch nicht unterstützt. Bitte eine ADF-Datei wählen.")
                return@let
            }
            val target = File(disksDir, picked)
            copyTo(it, target)
            disk = target.absolutePath
            if (running) {
                Native.insertDisk(target.absolutePath)?.let { e -> toast(e) } ?: toast("Disk: ${target.name}")
            } else {
                toast("Disk: ${target.name}")
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        Native.init(systemDir.absolutePath, saveDir.absolutePath)
        touchOn = setting("touchpad") == "1" && !controllerConnected()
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
            setOnTouchListener { _, e ->
                if (waitingKick && settingsView.visibility != View.VISIBLE) {
                    if (e.actionMasked == MotionEvent.ACTION_UP) pickRom.launch(arrayOf("*/*"))
                    true
                } else {
                    gameActive() && pointer.touch(e)
                }
            }
            setOnCapturedPointerListener { _, e -> pointer.captured(e) }
        }
        keyFull = KeyboardView(this, KeyLayout.full)
        dpad = DpadView(this) { padMask = it; controls.touch(padMask or fireMask) }
        fire = FireView(this) { fireMask = it; controls.touch(padMask or fireMask) }
        overflow = buildOverflow()
        settingsView = SettingsView(
            this, prefs, { applySettings() },
            { pickDisk.launch(arrayOf("*/*")) }, { pickRom.launch(arrayOf("*/*")) }, { closeSettings() },
            { applyLook() },
        )
        settingsView.visibility = View.GONE
        netStatus = TextView(this).apply {
            setTextColor(Color.WHITE)
            setBackgroundColor(0x99000000.toInt())
            textSize = 12f
            setPadding(dp(8), dp(4), dp(8), dp(4))
            visibility = View.GONE
        }

        root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            for (v in listOf(surface, touchLayer, keyFull, dpad, fire, overflow, settingsView)) {
                addView(v, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
            }
            addView(netStatus, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.TOP or Gravity.START))
            addOnLayoutChangeListener { _, l, t, r, b, _, _, _, _ ->
                if (r - l != lastW || b - t != lastH) {
                    lastW = r - l
                    lastH = b - t
                    post { relayout(lastW, lastH) }
                }
            }
        }
        setContentView(root)
        // A controller that shows up (or is there already) takes over from the touch controls.
        val inputs = getSystemService(android.hardware.input.InputManager::class.java)
        inputs.registerInputDeviceListener(object : android.hardware.input.InputManager.InputDeviceListener {
            override fun onInputDeviceAdded(id: Int) {
                if (controllerConnected()) { touchOn = false; applyVisibility() }
            }
            override fun onInputDeviceRemoved(id: Int) {
                if (!controllerConnected()) { touchOn = setting("touchpad") == "1"; applyVisibility() }
            }
            override fun onInputDeviceChanged(id: Int) {}
        }, null)
        hideBars()
        // The machine starts at once, with the last disk; the settings are
        // there for everything else.
        start()
        if (!running && !waitingKick) openSettings()
        applyVisibility()
    }

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()

    private fun gameActive() = running && settingsView.visibility != View.VISIBLE

    // ---------------------------------------------------------------- layout

    private fun relayout(w: Int, h: Int) {
        portrait = h > w
        // The screen's shape decides the artwork: a rotation or a handheld changes it.
        val look = lookString()
        if (look != appliedLook) {
            appliedLook = look
            Native.setLook(look)
        }
        val artwork = lookKey() != "none"
        // Portrait: the picture sits at the very top (under the camera hole, if any), as wide
        // as the screen. Landscape: centred, a little smaller with artwork so the monitor's
        // frame stays in view; a whole-window scene places the picture itself.
        val top = if (portrait) (root.rootWindowInsets?.displayCutout?.safeInsetTop ?: 0) else 0
        surface.layoutParams = FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT)
        val picW: Float
        val picH: Float
        val picX: Float
        val picY: Float
        if (portrait) {
            picW = w.toFloat()
            picH = picW * 3 / 4
            picX = 0f
            picY = top.toFloat()
        } else {
            val scaled = if (artwork) 0.9f else 1f
            picH = minOf(h.toFloat(), w * 3f / 4) * scaled
            picW = picH * 4 / 3
            picX = (w - picW) / 2
            picY = (h - picH) / 2
        }
        Native.setPicture(picX, picY, picW, picH)
        val below = h - top - (picW * 3 / 4).toInt()
        // One keyboard: under the picture in portrait, over the lower part in landscape (a bit
        // see-through, so the picture stays visible behind it).
        if (portrait) {
            keyFull.alpha = 1f
            keyFull.layoutParams = FrameLayout.LayoutParams(MATCH_PARENT, minOf(below, (w * 0.62f).toInt()), Gravity.BOTTOM)
        } else {
            keyFull.alpha = 0.8f
            keyFull.layoutParams = FrameLayout.LayoutParams((w * 0.8f).toInt(), (h * 0.5f).toInt(), Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL)
        }
        // The controls stay beside the picture in landscape, below it in portrait.
        val margin = dp(12)
        val pad = if (portrait) {
            minOf((below * 0.8f).toInt(), (w * 0.38f).toInt())
        } else {
            minOf(((w - h * 4 / 3) / 2 - 2 * margin), (h * 0.34f).toInt()).coerceAtLeast(dp(120))
        }
        // Portrait: the controls sit halfway between the picture and the bottom edge.
        val lift = if (portrait) {
            val oldTop = h - margin - pad
            val newTop = (picY + picH + oldTop) / 2
            maxOf(0, (oldTop - newTop).toInt())
        } else {
            0
        }
        dpad.layoutParams = FrameLayout.LayoutParams(pad, pad, Gravity.BOTTOM or Gravity.START).apply {
            setMargins(margin, margin, margin, margin + lift)
        }
        fire.stacked = !portrait
        fire.layoutParams = if (portrait) {
            FrameLayout.LayoutParams(pad, pad, Gravity.BOTTOM or Gravity.END).apply {
                setMargins(margin, margin, margin, margin + lift)
            }
        } else {
            FrameLayout.LayoutParams((pad * 0.62f).toInt(), (pad * 1.4f).toInt(), Gravity.CENTER_VERTICAL or Gravity.END).apply {
                setMargins(margin, margin, margin, margin)
            }
        }
        fire.invalidate()
        // Portrait: the three dots sit at the bottom right and the icons unfold upwards, clear
        // of the picture; landscape keeps them at the top right.
        val dots = dotsButton
        val wantDotsLast = portrait
        if ((overflow.getChildAt(overflow.childCount - 1) === dots) != wantDotsLast) {
            overflow.removeView(dots)
            overflow.addView(dots, if (wantDotsLast) overflow.childCount else 0)
        }
        // Portrait: the icons unfold to the left along the bottom edge, landscape: downwards.
        overflow.orientation = if (portrait) LinearLayout.HORIZONTAL else LinearLayout.VERTICAL
        overflowItems.orientation = overflow.orientation
        overflow.gravity = if (portrait) Gravity.CENTER_VERTICAL else Gravity.END
        for (i in 0 until overflowItems.childCount) {
            (overflowItems.getChildAt(i).layoutParams as LinearLayout.LayoutParams).apply {
                topMargin = if (portrait) 0 else dp(6)
                marginStart = if (portrait) dp(6) else 0
            }
        }
        overflow.layoutParams = FrameLayout.LayoutParams(
            WRAP_CONTENT, WRAP_CONTENT, (if (portrait) Gravity.BOTTOM else Gravity.TOP) or Gravity.END,
        ).apply {
            setMargins(dp(8), dp(8), dp(8), dp(8))
        }
        applyVisibility()
    }

    private fun applyVisibility() {
        keyFull.visibility = if (keyboardOn) View.VISIBLE else View.GONE
        val pads = touchOn && !keyboardOn && gameActive()
        dpad.visibility = if (pads) View.VISIBLE else View.GONE
        fire.visibility = if (pads) View.VISIBLE else View.GONE
        overflow.visibility = if (gameActive() || (waitingKick && settingsView.visibility != View.VISIBLE)) View.VISIBLE else View.GONE
        if (!keyboardOn) {
            keyFull.releaseAll()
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
            addView(circle("⌨") { keyboardOn = !keyboardOn; if (lastW > 0) relayout(lastW, lastH) else applyVisibility(); fold() })
            addView(circle("💾") { fold(); pickDisk.launch(arrayOf("*/*")) })
            addView(circle("🎮") { touchOn = !touchOn; applyVisibility(); fold() })
            addView(circle("🌐") { fold(); netplayMenu() })
            addView(circle("⚙") { fold(); openSettings() })
        }
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.END
            dotsButton = circle("⋮") {
                overflowItems.visibility = if (overflowItems.visibility == View.VISIBLE) View.GONE else View.VISIBLE
            }
            addView(dotsButton)
            addView(overflowItems)
        }
    }

    private fun fold() {
        overflowItems.visibility = View.GONE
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
        if (running) {
            Native.pause(false)
            grabMouse()
        }
        applyVisibility()
    }

    /** The artwork and the CRT shader change on the spot, the machine keeps running. */
    private fun applyLook() {
        appliedLook = lookString()
        Native.setLook(appliedLook)
        if (lastW > 0) relayout(lastW, lastH)
    }

    private fun applySettings() {
        settingsView.visibility = View.GONE
        start()
    }

    // --------------------------------------------------------------- running

    private fun start() {
        pointer.gain = setting("speed").toFloat()
        Native.stop()
        if (!hasKickstart()) {
            // No ROM: nothing to emulate. The monitor asks for the Kickstart disk.
            waitingKick = true
            running = false
            appliedLook = lookString()
            Native.idle(File(scenesDir(), "insertkick.png").absolutePath, appliedLook)?.let { toast(it) }
            settingsView.visibility = View.GONE
            if (lastW > 0) relayout(lastW, lastH)
            hideBars()
            applyVisibility()
            return
        }
        waitingKick = false
        val error = Native.start(setting("model"), setting("video"), disk, machineOptions())
        if (error != null) {
            running = false
            toast(error)
            return
        }
        running = true
        if (lastW > 0) relayout(lastW, lastH)
        Native.pause(false)
        settingsView.visibility = View.GONE
        hideBars()
        grabMouse()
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
            if ((back || e.keyCode == KeyEvent.KEYCODE_BUTTON_START) && running) {
                if (e.action == KeyEvent.ACTION_UP) closeSettings()
                return true
            }
            return super.dispatchKeyEvent(e)
        }
        if (gameActive()) {
            if (e.keyCode == KeyEvent.KEYCODE_BUTTON_START || e.keyCode == KeyEvent.KEYCODE_BACK ||
                e.keyCode == KeyEvent.KEYCODE_BUTTON_MODE
            ) {
                if (e.action == KeyEvent.ACTION_UP) openSettings()
                return true
            }
            if (pointer.trigger(e.keyCode, e.action == KeyEvent.ACTION_DOWN)) return true
            if (controls.key(e)) return true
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


    // ---- Netplay -------------------------------------------------------------------------

    private fun netplayMenu() {
        val items = if (netplayOn) arrayOf("Netplay beenden") else arrayOf("Neue Einladung (Host)", "Einladung einfügen (Gast)")
        AlertDialog.Builder(this).setTitle("Netplay").setItems(items) { _, which ->
            when {
                netplayOn -> stopNetplay()
                which == 0 -> startNetplay(true, "")
                else -> askInvitation()
            }
        }.show()
    }

    private fun askInvitation() {
        val box = EditText(this).apply {
            hint = "Code des Hosts"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            setSingleLine(true)
            clipText()?.let { setText(it) }
        }
        AlertDialog.Builder(this).setTitle("Einladung einfügen").setView(box)
            .setPositiveButton("Beitreten") { _, _ -> startNetplay(false, box.text.toString().trim()) }
            .setNeutralButton("Einfügen") { _, _ -> askInvitation() }
            .setNegativeButton("Abbrechen", null).show()
    }

    private fun clipText(): String? {
        val clip = (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).primaryClip
        return clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString()?.trim()
            ?.takeIf { it.isNotEmpty() }
    }

    private fun startNetplay(host: Boolean, code: String) {
        if (host && !hasKickstart()) {
            toast("Als Host brauchst du ein Kickstart-ROM. Als Gast nicht: der Host schickt sie.")
            return
        }
        if (!host && code.isEmpty()) {
            toast("Kein Code eingefügt")
            return
        }
        Native.stop()
        val answer = Native.netplayStart(
            if (host) "host" else "guest", code, setting("model"), setting("video"), disk,
            machineOptions(), 2, 8, false,
        )
        if (answer.startsWith("!")) {
            toast(answer.drop(1))
            start()
            return
        }
        netplayOn = true
        running = true
        waitingKick = false
        settingsView.visibility = View.GONE
        if (lastW > 0) relayout(lastW, lastH)
        Native.pause(false)
        hideBars()
        applyVisibility()
        netStatus.visibility = View.VISIBLE
        netStatus.text = "Netzwerkspiel startet ..."
        pollNetplay()
        if (host) showInvitation(answer)
    }

    private fun showInvitation(code: String) {
        val clipboard = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        clipboard.setPrimaryClip(ClipData.newPlainText("Copperline-Einladung", code))
        AlertDialog.Builder(this).setTitle("Einladung (kopiert)")
            .setMessage("Der Code liegt in der Zwischenablage. Schick ihn deinem Mitspieler. Das Spiel startet, sobald er beigetreten ist.\n\n$code")
            .setPositiveButton("Nochmal kopieren") { _, _ ->
                clipboard.setPrimaryClip(ClipData.newPlainText("Copperline-Einladung", code))
            }
            .setNegativeButton("Schließen", null).show()
    }

    private fun pollNetplay() {
        if (!netplayOn) return
        val parts = Native.netplayStatus().split("|", limit = 2)
        val state = parts[0].toIntOrNull() ?: 0
        val text = parts.getOrElse(1) { "" }
        if (state == 3) {
            toast("Netplay beendet: $text")
            stopNetplay()
            return
        }
        netStatus.text = text
        netHandler.postDelayed({ pollNetplay() }, 500)
    }

    private fun stopNetplay() {
        netplayOn = false
        netStatus.visibility = View.GONE
        Native.stop()
        running = false
        start()
    }

    private fun toast(text: String) = Toast.makeText(this, text, Toast.LENGTH_LONG).show()
}
