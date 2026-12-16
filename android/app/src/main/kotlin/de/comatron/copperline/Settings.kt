package de.comatron.copperline

import android.app.AlertDialog
import android.content.Context
import android.content.SharedPreferences
import android.graphics.Color
import android.view.Gravity
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

/** One choice among a few: what it is called, the stored value and the label of each value. */
class Setting(
    val key: String,
    val title: String,
    val values: List<Pair<String, String>>,
    val default: String,
)

object Settings {
    val machine = listOf(
        Setting("model", "Maschine", listOf("A500" to "Amiga 500", "A1200" to "Amiga 1200"), "A500"),
        Setting("video", "Videonorm", listOf("PAL" to "PAL (50 Hz)", "NTSC" to "NTSC (60 Hz)"), "PAL"),
        Setting(
            "chip", "Chip-RAM",
            listOf("auto" to "Standard der Maschine", "512" to "512 KB", "1024" to "1 MB", "2048" to "2 MB"),
            "auto",
        ),
        Setting(
            "slow", "Slow-RAM (Trapdoor)",
            listOf("auto" to "Standard der Maschine", "0" to "keins", "512" to "512 KB", "1024" to "1 MB", "1536" to "1,5 MB"),
            "auto",
        ),
        Setting(
            "fast", "Fast-RAM",
            listOf(
                "auto" to "Standard der Maschine", "0" to "keins", "1024" to "1 MB", "2048" to "2 MB",
                "4096" to "4 MB", "8192" to "8 MB",
            ),
            "auto",
        ),
        Setting("wp", "Disketten schreibgeschützt", listOf("0" to "Aus", "1" to "An"), "1"),
        Setting(
            "ra", "Run-Ahead (weniger Eingabeverzögerung, braucht mehr Rechenleistung)",
            listOf("0" to "Aus", "1" to "1 Frame", "2" to "2 Frames"), "0",
        ),
        Setting("fs", "Floppy-Geräusche (nur A500)", listOf("0" to "Aus", "1" to "An"), "1"),
    )
    /** Shown and applied at once, without restarting the machine. */
    val look = listOf(
        Setting(
            "scene", "Umgebung (Querformat)",
            listOf(
                "c1084" to "Monitor Commodore 1084 (Cabin)",
                "a500" to "Amiga 500 (Vollbild)",
                "stars" to "Sternenhimmel",
                "none" to "Keine",
            ),
            "c1084",
        ),
        Setting("crt", "CRT-Shader (Lottes)", listOf("0" to "Aus", "1" to "An"), "1"),
    )
    val input = listOf(
        Setting(
            "speed", "Mausgeschwindigkeit",
            listOf("0.25" to "Langsam", "0.4" to "Normal", "0.6" to "Schnell", "0.9" to "Sehr schnell"),
            "0.4",
        ),
        Setting("touchpad", "Touch-Steuerung beim Start", listOf("0" to "Aus", "1" to "An"), "1"),
    )

    fun get(prefs: SharedPreferences, s: Setting): String = prefs.getString(s.key, s.default) ?: s.default

    /** The options string for the core: only what differs from the machine's defaults. */
    fun options(prefs: SharedPreferences): String {
        val out = ArrayList<String>()
        for (key in listOf("chip", "slow", "fast", "wp", "ra")) {
            val s = machine.first { it.key == key }
            val v = get(prefs, s)
            if (v != "auto" && !((key == "wp" || key == "ra") && v == "0")) out.add("$key=$v")
        }
        if (get(prefs, look.first { it.key == "crt" }) == "0") out.add("crt=0")
        return out.joinToString(";")
    }
}

/** The machine configuration, as a list of rows in the usual Android style. Works in either orientation. */
class SettingsView(
    context: Context,
    private val prefs: SharedPreferences,
    private val onApply: () -> Unit,
    private val onDisk: () -> Unit,
    private val onRom: () -> Unit,
    private val onClose: () -> Unit,
    private val onLook: () -> Unit,
) : ScrollView(context) {
    private val list = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        val pad = (16 * resources.displayMetrics.density).toInt()
        setPadding(pad * 2, pad, pad * 2, pad * 2)
    }
    private val rows = ArrayList<Pair<Setting, TextView>>()

    init {
        setBackgroundColor(Color.rgb(18, 18, 20))
        isFillViewport = true
        addView(list)
        title("Kickstart und Laufwerk")
        list.addView(button("1. Kickstart-ROM wählen (nötig)") { onRom() })
        list.addView(button("2. Disk wählen (ADF)") { onDisk() })
        title("Bild")
        Settings.look.forEach { row(it, live = true) }
        title("Maschine")
        Settings.machine.forEach { row(it) }
        title("Eingabe")
        Settings.input.forEach { row(it) }
        list.addView(button("Maschine neu starten (Änderungen übernehmen)") { onApply() })
        list.addView(button("Zurück zum Spiel") { onClose() })
    }

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()

    private fun title(text: String) {
        list.addView(TextView(context).apply {
            this.text = text
            setTextColor(Color.rgb(110, 170, 255))
            textSize = 14f
            setPadding(0, dp(18), 0, dp(4))
        })
    }

    private fun button(text: String, click: () -> Unit) = Button(context).apply {
        this.text = text
        isFocusable = true
        setOnClickListener { click() }
    }

    private fun row(s: Setting, live: Boolean = false) {
        val value = TextView(context).apply { setTextColor(Color.LTGRAY); textSize = 14f }
        val box = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            isFocusable = true
            isClickable = true
            setPadding(0, dp(10), 0, dp(10))
            addView(TextView(context).apply { text = s.title; setTextColor(Color.WHITE); textSize = 18f })
            addView(value)
            setOnFocusChangeListener { v, focus -> v.setBackgroundColor(if (focus) Color.argb(60, 110, 170, 255) else Color.TRANSPARENT) }
            setOnClickListener {
                val labels = s.values.map { it.second }.toTypedArray()
                AlertDialog.Builder(context).setTitle(s.title).setItems(labels) { _, i ->
                    prefs.edit().putString(s.key, s.values[i].first).apply()
                    refresh()
                    if (live) onLook()
                }.show()
            }
        }
        rows.add(s to value)
        list.addView(box)
    }

    fun refresh() {
        for ((s, view) in rows) {
            val v = Settings.get(prefs, s)
            view.text = s.values.firstOrNull { it.first == v }?.second ?: v
        }
    }

    override fun onVisibilityChanged(changed: View, visibility: Int) {
        super.onVisibilityChanged(changed, visibility)
        if (visibility == VISIBLE) refresh()
    }
}
