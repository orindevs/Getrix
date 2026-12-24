package com.getrix.orin

import android.app.Activity
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Bundle
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.net.HttpURLConnection
import java.net.URL
import org.json.JSONArray
import org.json.JSONObject

/**
 * Seal-style quick download sheet (Qasim, 2026-12-23): sharing a link
 * from TikTok / any supported platform / any app shows this translucent
 * bottom sheet over the previous app instead of opening full Getrix.
 * Shows probe thumbnail + title + platform, download type
 * (Video/Audio/Playlist when present), quality, save location, Start.
 * Start hands a `getrixquick:{json}` request to MainActivity (which
 * starts the download in the Rust core and moves its task to back),
 * toasts, and returns to the previous app.
 *
 * Play flavor: media hosts are fail-closed against the same allowlist
 * as crates/dm-media PLAY_SAFE_ALLOWED_HOSTS (mirror below — keep in
 * sync). Direct files and torrents are always allowed. Full: any host.
 */
class QuickShareActivity : Activity() {

    private val prefs by lazy { getSharedPreferences("getrix_quick", MODE_PRIVATE) }
    private var link: String = ""
    private var kind: String = "media" // media | direct | torrent
    private var preset: String = "best"
    private var downloadType: String = "video" // video | audio | playlist
    private var entryUrls: List<String> = emptyList()
    private var blocked: Boolean = false
    private var fileHost: Boolean = false
    private var probedTitle: String = ""
    private var probedThumb: String = ""
    private var probeDone: Boolean = false
    private var qualityOptions: List<QualityOption> = emptyList()
    private var selectedOption: QualityOption? = null

    /** One quality the probe actually offers; [selector] already
     *  carries its audio leg (video+audio merge pair or combined). */
    private data class QualityOption(
        val id: String, val label: String, val hint: String,
        val selector: String, val formatIds: List<String>,
        val merge: Boolean, val audioOnly: Boolean, val preset: String?,
        val qualityHeight: Int,
    )

    private lateinit var titleView: TextView
    private lateinit var subView: TextView
    private lateinit var thumbView: ImageView
    private lateinit var statusView: TextView
    private lateinit var typeRow: LinearLayout
    private lateinit var qualityRow: LinearLayout
    private lateinit var startButton: Button
    private var night: Boolean = false

    private val ink get() = if (night) Color.rgb(0xF5, 0xF1, 0xEA) else Color.rgb(0x24, 0x1D, 0x14)
    private val muted get() = if (night) Color.rgb(0xA7, 0x9E, 0x91) else Color.rgb(0x6E, 0x62, 0x52)
    private val amber = Color.rgb(0xF5, 0xA5, 0x24)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        night = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES
        link = ShareIntake.extract(this, intent) ?: ""
        // Exported activity: any app can send here. Only links the
        // sheet can honestly present are accepted, and nothing
        // starts without the user's Start tap below (audit High 1:
        // the old autoStart branch let an arbitrary caller start a
        // download with no gesture at all).
        if (link.isEmpty() || !isSheetLink(this, link)) {
            if (link.isNotEmpty()) {
                Toast.makeText(this, "That link can't be downloaded in Getrix", Toast.LENGTH_SHORT).show()
            }
            finish(); return
        }
        kind = classify(link)
        preset = prefs.getString("defaultQuality", "best") ?: "best"
        if (preset == "audio") { downloadType = "audio" }

        // Quick download settings (mirrored from the app by MainActivity):
        // disabled -> old behaviour (open Getrix); auto-start -> start now.
        if (!prefs.getBoolean("enabled", true)) { openMain(link); finish(); return }
        // Play: only YouTube stays blocked; any other unsupported
        // link classified as direct above and downloads as a file.
        blocked = kind == "media" && BuildConfig.FLAVOR_NAME == "play" && !playAllowed(link)
        // No auto-start: the sheet is the consent surface. The
        // "autoStart" quick setting no longer bypasses it, because
        // an explicit SEND from any app is indistinguishable from
        // the user sharing.

        buildSheet()
        if (blocked) {
            statusView.text = "This site isn't supported in the Play version. " +
                "Open Getrix to see the supported platforms — direct file links and torrents always work."
            startButton.isEnabled = false
            startButton.alpha = 0.45f
        } else if (kind == "media") {
            // Always auto-fetch details (thumbnail/title/duration/
            // formats) on open — Qasim requirement; the old
            // autoProbe gate could leave a bare sheet.
            statusView.text = "Fetching video details…"
            probe()
        } else {
            statusView.text = when {
                kind == "torrent" -> "Torrent · peers and trackers can see your IP address."
                fileHost -> "File-host link · direct file download."
                kind == "direct" -> "Direct file download."
                else -> "Ready to download."
            }
            if (kind == "direct") probeDirect()
        }
    }

    /** Only supported media sites get the quality sheet: Play
     *  allowlist in the Play flavor, known yt-dlp sites in Full.
     *  File-host pages and unknown links are direct downloads. */
    private fun classify(l: String): String {
        if (l.startsWith("magnet:", true) || l.contains(".torrent", true)) return "torrent"
        val host = hostOf(l)
        if (FILE_HOSTS.any { host == it || host.endsWith(".$it") }) {
            fileHost = true
            return "direct"
        }
        if (DIRECT_EXT.containsMatchIn(Uri.parse(l).path ?: "")) return "direct"
        val media = if (BuildConfig.FLAVOR_NAME == "play") {
            playAllowed(l) || host == "youtube.com" || host.endsWith(".youtube.com") ||
                host == "youtu.be"
        } else {
            PLAY_ALLOWED_HOSTS.any { host == it || host.endsWith(".$it") } ||
                FULL_MEDIA_HOSTS.any { host == it || host.endsWith(".$it") }
        }
        return if (media) "media" else "direct"
    }

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()

    private fun rounded(bg: Int, radius: Int, stroke: Int? = null): GradientDrawable =
        GradientDrawable().apply {
            setColor(bg); cornerRadius = dp(radius).toFloat()
            if (stroke != null) setStroke(dp(1), stroke)
        }

    /** Lucide vector icon (res/drawable/ic_lucide_*), tinted, sized. */
    private fun lucide(res: Int, tint: Int, sizeDp: Int = 18): android.graphics.drawable.Drawable? =
        runCatching {
            val d = androidx.core.content.ContextCompat.getDrawable(this, res)?.mutate()
            d?.setTint(tint)
            d?.setBounds(0, 0, dp(sizeDp), dp(sizeDp))
            d
        }.getOrNull()

    private fun TextView.withIcon(res: Int, tint: Int, sizeDp: Int = 18) {
        setCompoundDrawables(lucide(res, tint, sizeDp), null, null, null)
        compoundDrawablePadding = dp(7)
        gravity = Gravity.CENTER_VERTICAL
    }

    private fun chip(
        label: String, selected: Boolean, icon: Int? = null, onClick: () -> Unit,
    ): Button =
        Button(this).apply {
            text = label; isAllCaps = false; textSize = 14f
            val fg = if (selected) Color.rgb(0x20, 0x15, 0x03) else ink
            setTextColor(fg)
            if (icon != null) withIcon(icon, fg, 17)
            background = rounded(
                if (selected) amber else if (night) Color.rgb(0x26, 0x23, 0x20) else Color.rgb(0xEF, 0xE6, 0xD8),
                14, if (selected) null else Color.argb(70, 0xF5, 0xA5, 0x24),
            )
            setPadding(dp(14), dp(6), dp(14), dp(6))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { marginEnd = dp(8) }
            setOnClickListener { onClick() }
        }

    private fun label(text: String, icon: Int? = null): TextView = TextView(this).apply {
        this.text = text; textSize = 13f; setTextColor(muted)
        setPadding(0, dp(14), 0, dp(6))
        if (icon != null) withIcon(icon, muted, 15)
    }

    private fun buildSheet() {
        val sheetBg = if (night) Color.rgb(0x1C, 0x1B, 0x19) else Color.rgb(0xFB, 0xF7, 0xEF)
        val sheet = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = GradientDrawable().apply {
                setColor(sheetBg)
                cornerRadii = floatArrayOf(
                    dp(26).toFloat(), dp(26).toFloat(), dp(26).toFloat(), dp(26).toFloat(),
                    0f, 0f, 0f, 0f,
                )
                setStroke(dp(1), Color.argb(80, 0xF5, 0xA5, 0x24))
            }
            setPadding(dp(20), dp(10), dp(20), dp(20))
            isClickable = true
        }
        // Drag handle
        sheet.addView(View(this).apply {
            background = rounded(muted, 3)
            layoutParams = LinearLayout.LayoutParams(dp(44), dp(5)).apply {
                gravity = Gravity.CENTER_HORIZONTAL; bottomMargin = dp(12)
            }
        })
        sheet.addView(LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(TextView(this@QuickShareActivity).apply {
                text = "Configure before download"; textSize = 20f
                typeface = Typeface.DEFAULT_BOLD; setTextColor(ink)
                layoutParams = LinearLayout.LayoutParams(
                    0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f,
                )
            })
            addView(android.widget.ImageButton(this@QuickShareActivity).apply {
                setImageDrawable(lucide(R.drawable.ic_lucide_x, muted, 20))
                background = null
                contentDescription = "Close"
                setPadding(dp(8), dp(8), dp(8), dp(8))
                setOnClickListener { finish() }
            })
        })
        thumbView = ImageView(this).apply {
            scaleType = ImageView.ScaleType.CENTER_CROP
            visibility = View.GONE
            background = rounded(if (night) Color.rgb(0x26, 0x23, 0x20) else Color.rgb(0xEF, 0xE6, 0xD8), 16)
            clipToOutline = true
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(180),
            ).apply { topMargin = dp(14) }
        }
        sheet.addView(thumbView)
        titleView = TextView(this).apply {
            text = displayTitle(); textSize = 16f; typeface = Typeface.DEFAULT_BOLD
            setTextColor(ink); maxLines = 2; setPadding(0, dp(12), 0, 0)
        }
        sheet.addView(titleView)
        subView = TextView(this).apply {
            text = platformLabel(); textSize = 13f; setTextColor(muted)
            setPadding(0, dp(3), 0, 0)
            withIcon(
                when (kind) {
                    "torrent" -> R.drawable.ic_lucide_magnet
                    "direct" -> R.drawable.ic_lucide_file
                    else -> R.drawable.ic_lucide_globe
                },
                muted, 15,
            )
        }
        sheet.addView(subView)
        statusView = TextView(this).apply {
            text = "Checking link…"; textSize = 13f; setTextColor(muted)
            setPadding(0, dp(8), 0, 0)
        }
        sheet.addView(statusView)

        if (kind == "media") {
            sheet.addView(label("Download type", R.drawable.ic_lucide_sliders))
            typeRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
            sheet.addView(typeRow)
            renderTypeRow()
            sheet.addView(label("Quality", R.drawable.ic_lucide_gauge))
            qualityRow = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
            sheet.addView(qualityRow)
            renderQualityRow()
        }
        val saveName = getSharedPreferences("getrix_storage", MODE_PRIVATE)
            .getString("tree_name", null)
        sheet.addView(label("Save to", R.drawable.ic_lucide_folder))
        sheet.addView(TextView(this).apply {
            text = saveName ?: "Downloads/Getrix"; textSize = 14f; setTextColor(ink)
            withIcon(R.drawable.ic_lucide_folder, amber, 17)
        })

        startButton = Button(this).apply {
            text = "Start download"; isAllCaps = false; textSize = 16f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.rgb(0x20, 0x15, 0x03))
            withIcon(R.drawable.ic_lucide_download, Color.rgb(0x20, 0x15, 0x03), 19)
            background = rounded(amber, 16)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(54),
            ).apply { topMargin = dp(18) }
            setOnClickListener { startDownload() }
        }
        sheet.addView(startButton)
        sheet.addView(Button(this).apply {
            text = "Cancel"; isAllCaps = false; textSize = 15f; setTextColor(muted)
            withIcon(R.drawable.ic_lucide_x, muted, 16)
            background = null
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(48),
            )
            setOnClickListener { finish() }
        })

        val scroll = ScrollView(this).apply {
            addView(sheet)
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM,
            )
        }
        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.argb(140, 0, 0, 0))
            addView(scroll)
            setOnClickListener { finish() }
        }
        setContentView(root)
    }

    private fun renderTypeRow() {
        if (!::typeRow.isInitialized) return
        typeRow.removeAllViews()
        typeRow.addView(chip("Audio", downloadType == "audio", R.drawable.ic_lucide_music) {
            downloadType = "audio"
            selectedOption = qualityOptions.firstOrNull { it.audioOnly } ?: selectedOption
            renderTypeRow(); renderQualityRow()
        })
        typeRow.addView(chip("Video", downloadType == "video", R.drawable.ic_lucide_film) {
            downloadType = "video"; if (preset == "audio") preset = "best"
            if (selectedOption?.audioOnly == true) {
                selectedOption = qualityOptions.firstOrNull { !it.audioOnly }
            }
            renderTypeRow(); renderQualityRow()
        })
        if (entryUrls.size > 1) {
            typeRow.addView(chip("Playlist (${entryUrls.size})", downloadType == "playlist", R.drawable.ic_lucide_list) {
                downloadType = "playlist"; if (preset == "audio") preset = "best"
                renderTypeRow(); renderQualityRow()
            })
        }
    }

    private fun renderQualityRow() {
        if (!::qualityRow.isInitialized) return
        qualityRow.removeAllViews()
        fun addChip(text: String, selected: Boolean, onClick: () -> Unit) {
            qualityRow.addView(chip(
                text, selected,
                if (selected) R.drawable.ic_lucide_check else R.drawable.ic_lucide_film,
            ) { onClick() }.apply {
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { bottomMargin = dp(8) }
                gravity = Gravity.CENTER_VERTICAL
            })
        }
        if (downloadType == "playlist") {
            addChip("Best · highest quality with audio, per item", preset != "audio") {
                preset = "best"; renderQualityRow()
            }
            return
        }
        val options = qualityOptions.filter { it.audioOnly == (downloadType == "audio") }
        if (options.isEmpty()) {
            if (!probeDone) {
                addChip("Fetching the qualities this site offers…", false) {}
            } else if (downloadType == "audio") {
                addChip("Best audio", true) {}
            } else {
                // Probe failed: one honest fallback, no invented heights.
                addChip("Best available · highest quality with audio", true) {
                    preset = "best"; selectedOption = null; renderQualityRow()
                }
            }
            return
        }
        for (o in options) {
            addChip("${o.label} · ${o.hint}", selectedOption?.id == o.id) {
                selectedOption = o
                o.preset?.let { preset = it }
                renderQualityRow()
            }
        }
    }

    /** Derive real quality options from probed formats, mirroring
     *  crates/dm-media quality_options: group by short-side height
     *  (portrait 1080x1920 is 1080p), video-only formats pair with
     *  the best audio format for an ffmpeg merge, combined files
     *  stand alone. Unknown acodec on a video format means combined
     *  (Instagram progressive), "none" means video-only. */
    private fun deriveQualityOptions(formats: JSONArray): List<QualityOption> {
        data class Fmt(
            val id: String, val ext: String, val w: Int, val h: Int,
            val fps: Double, val size: Long, val approx: Boolean,
            val videoOnly: Boolean, val audioOnly: Boolean, val combined: Boolean,
            val abr: Double,
        ) {
            val quality get() = when {
                w > 0 && h > 0 -> minOf(w, h)
                h > 0 -> h
                else -> w
            }
        }
        val fmts = mutableListOf<Fmt>()
        for (i in 0 until formats.length()) {
            val f = formats.optJSONObject(i) ?: continue
            val id = f.optString("format_id")
            if (id.isEmpty() || f.optString("format_note") == "storyboard") continue
            val vcodec = if (f.isNull("vcodec")) null else f.optString("vcodec").ifEmpty { null }
            val acodec = if (f.isNull("acodec")) null else f.optString("acodec").ifEmpty { null }
            val w = f.optInt("width", 0); val h = f.optInt("height", 0)
            val hasVideo = vcodec != "none" && (vcodec != null || w > 0 || h > 0)
            val hasAudio = acodec != "none" && (acodec != null || hasVideo)
            if (!hasVideo && !hasAudio) continue
            val exact = f.optLong("filesize", 0)
            val approxSize = f.optLong("filesize_approx", 0)
            fmts += Fmt(
                id, f.optString("ext"), w, h, f.optDouble("fps", 0.0),
                if (exact > 0) exact else approxSize, exact <= 0 && approxSize > 0,
                hasVideo && !hasAudio, hasAudio && !hasVideo, hasVideo && hasAudio,
                f.optDouble("abr", f.optDouble("tbr", 0.0)),
            )
        }
        val bestAudio = fmts.filter { it.audioOnly }
            .maxWithOrNull(compareBy({ it.abr }, { it.size }))
        val anyAudio = fmts.any { it.audioOnly || it.combined }
        fun sizeText(bytes: Long, approx: Boolean): String =
            if (bytes <= 0) "" else " · " + (if (approx) "≈ " else "") + humanSize(bytes)
        val options = mutableListOf<QualityOption>()
        val groups = fmts.filter { !it.audioOnly && it.quality > 0 }
            .groupBy { it.quality }.toSortedMap(reverseOrder())
        var first = true
        for ((quality, group) in groups) {
            val rank = compareBy<Fmt>({ it.fps }, { it.size })
            val combined = group.filter { it.combined }.maxWithOrNull(rank)
            val videoOnly = group.filter { it.videoOnly }.maxWithOrNull(rank)
            val merged = if (videoOnly != null && bestAudio != null &&
                (combined == null || videoOnly.fps > combined.fps ||
                    (videoOnly.fps == combined.fps && videoOnly.size > combined.size))
            ) videoOnly else null
            val chosen = merged ?: combined ?: videoOnly ?: continue
            if (chosen.videoOnly && bestAudio == null && anyAudio) continue
            val fpsSuffix = if (chosen.fps >= 48) "${chosen.fps.toInt()}" else ""
            val label = (if (first) "Best · " else "") + "${quality}p$fpsSuffix"
            val dims = if (chosen.w > 0 && chosen.h > 0) "${chosen.w}×${chosen.h} · " else ""
            val audioNote = when {
                merged != null -> "video + audio, merged"
                chosen.combined -> "with audio"
                else -> "no audio track on this site"
            }
            val total = chosen.size + (if (merged != null) bestAudio?.size ?: 0 else 0)
            options += QualityOption(
                id = "q$quality",
                label = label,
                hint = dims + chosen.ext.uppercase() + " · " + audioNote +
                    sizeText(total, chosen.approx || (merged != null && bestAudio?.approx == true)),
                selector = if (merged != null) "${chosen.id}+${bestAudio!!.id}" else chosen.id,
                formatIds = if (merged != null) listOf(chosen.id, bestAudio!!.id) else listOf(chosen.id),
                merge = merged != null,
                audioOnly = false,
                preset = when {
                    first -> "best"
                    quality == 1080 -> "1080p"
                    quality == 720 -> "720p"
                    else -> null
                },
                qualityHeight = quality,
            )
            first = false
        }
        if (bestAudio != null) {
            options += QualityOption(
                id = "audio", label = "Audio",
                hint = bestAudio.ext.uppercase() + " · audio only" +
                    sizeText(bestAudio.size, bestAudio.approx),
                selector = bestAudio.id, formatIds = listOf(bestAudio.id),
                merge = false, audioOnly = true, preset = "audio", qualityHeight = 0,
            )
        } else if (fmts.any { it.combined }) {
            options += QualityOption(
                id = "audio", label = "Audio", hint = "audio only",
                selector = "ba/b", formatIds = emptyList(),
                merge = false, audioOnly = true, preset = "audio", qualityHeight = 0,
            )
        }
        return options
    }

    private fun humanSize(bytes: Long): String {
        if (bytes < 1024) return "$bytes B"
        val units = listOf("KB", "MB", "GB")
        var v = bytes.toDouble(); var u = -1
        while (v >= 1024 && u < units.size - 1) { v /= 1024; u++ }
        return if (v >= 100) "${v.toInt()} ${units[u]}" else "%.1f %s".format(v, units[u])
    }

    /** Direct/file-host sheet: filename + size + type from a HEAD
     *  request (bounded, best-effort) so Start is an informed tap. */
    private fun probeDirect() {
        Thread {
            try {
                val conn = URL(link).openConnection() as HttpURLConnection
                conn.requestMethod = "HEAD"
                conn.connectTimeout = 8000; conn.readTimeout = 8000
                conn.instanceFollowRedirects = true
                conn.setRequestProperty("User-Agent", "Mozilla/5.0 (Android) Getrix")
                val code = conn.responseCode
                if (code in 200..399) {
                    val size = conn.contentLengthLong
                    val type = conn.contentType?.substringBefore(';')?.trim().orEmpty()
                    val disposition = conn.getHeaderField("Content-Disposition").orEmpty()
                    val named = Regex("filename\\*?=(?:UTF-8'')?\"?([^\";]+)")
                        .find(disposition)?.groupValues?.get(1)?.trim()
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        if (!named.isNullOrEmpty()) titleView.text = Uri.decode(named)
                        val parts = listOf(
                            if (fileHost) "File-host link" else "Direct file",
                            if (size > 0) humanSize(size) else null,
                            type.takeIf { it.isNotEmpty() },
                        ).filterNotNull()
                        statusView.text = parts.joinToString(" · ")
                    }
                }
                conn.disconnect()
            } catch (t: Throwable) { /* preview is optional */ }
        }.start()
    }

    private fun displayTitle(): String = when (kind) {
        "torrent" -> Uri.parse(link).getQueryParameter("dn")
            ?: link.substringAfterLast('/').substringBefore('?').ifEmpty { "Torrent" }
        "direct" -> Uri.decode(link.substringAfterLast('/').substringBefore('?'))
            .ifEmpty { "File download" }
        else -> platformLabel()
    }

    private fun platformLabel(): String {
        if (kind != "media") return if (kind == "torrent") "Torrent" else hostOf(link)
        val host = hostOf(link)
        return PLATFORM_NAMES.entries.firstOrNull { (d, _) ->
            host == d || host.endsWith(".$d")
        }?.value ?: host
    }

    private fun hostOf(l: String): String =
        (Uri.parse(l).host ?: "").lowercase().removePrefix("www.")

    private fun playAllowed(l: String): Boolean {
        val host = hostOf(l)
        return PLAY_ALLOWED_HOSTS.any { host == it || host.endsWith(".$it") }
    }

    private fun pickDefaultOption(): QualityOption? {
        if (qualityOptions.isEmpty()) return null
        qualityOptions.firstOrNull { it.preset == preset }?.let { return it }
        val cap = when (preset) { "1080p" -> 1080; "720p" -> 720; else -> null }
        if (cap != null) {
            qualityOptions.firstOrNull {
                !it.audioOnly && it.qualityHeight in 1..cap
            }?.let { return it }
        }
        return qualityOptions.firstOrNull { !it.audioOnly } ?: qualityOptions.first()
    }

    /** Probe metadata (thumbnail/title/playlist) via bundled yt-dlp. */
    private fun probe() {
        Thread {
            YtDlpBridge.init(this)
            val args = arrayOf(
                "-J", "--ignore-config", "--flat-playlist", "--no-warnings",
                "--socket-timeout", "10", "--retries", "2",
                "--extractor-retries", "1", "--", link,
            )
            val reply = try {
                JSONObject(YtDlpBridge.runJson(args, ""))
            } catch (t: Throwable) { null }
            val output = reply?.optString("output") ?: ""
            val json = try {
                val start = output.indexOf('{')
                if (start >= 0) JSONObject(output.substring(start)) else null
            } catch (t: Throwable) { null }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                probeDone = true
                if (json == null) {
                    statusView.text = "Couldn't fetch preview — you can still start the download."
                    renderQualityRow()
                    return@runOnUiThread
                }
                val entries = json.optJSONArray("entries")
                if (entries != null && entries.length() > 1) {
                    entryUrls = (0 until entries.length()).mapNotNull { i ->
                        val e = entries.optJSONObject(i) ?: return@mapNotNull null
                        e.optString("webpage_url").ifEmpty { e.optString("url") }
                            .takeIf { isHttpUrl(it) }
                            // Play: playlist entries get the same
                            // allowlist as the shared link itself.
                            ?.takeIf {
                                BuildConfig.FLAVOR_NAME != "play" || playAllowed(it)
                            }
                    }.take(MAX_ENTRIES)
                }
                json.optString("title").takeIf { it.isNotEmpty() }?.let {
                    titleView.text = it; probedTitle = it
                }
                val extractor = json.optString("extractor_key")
                val duration = json.optLong("duration", 0)
                subView.text = listOf(
                    platformLabel(),
                    extractor.takeIf { it.isNotEmpty() && !it.equals("generic", true) },
                    if (duration > 0) "%d:%02d".format(duration / 60, duration % 60) else null,
                    if (entryUrls.size > 1) "${entryUrls.size} items" else null,
                ).filterNotNull().distinct().joinToString(" · ")
                val formats = json.optJSONArray("formats")
                qualityOptions = if (formats != null) deriveQualityOptions(formats) else emptyList()
                selectedOption = pickDefaultOption()
                val formatCount = formats?.length() ?: 0
                statusView.text = if (formatCount > 0) {
                    "Ready to download · $formatCount formats available."
                } else {
                    "Ready to download."
                }
                renderTypeRow()
                renderQualityRow()
                val thumb = json.optString("thumbnail")
                    .ifEmpty { json.optJSONArray("thumbnails")?.let {
                        it.optJSONObject(it.length() - 1)?.optString("url") ?: ""
                    } ?: "" }
                if (thumb.startsWith("http")) {
                    probedThumb = thumb
                    if (prefs.getBoolean("showThumbnail", true)) loadThumbnail(thumb)
                }
            }
        }.start()
    }

    private fun loadThumbnail(url: String) {
        Thread {
            // Bounded fetch+decode (audit Android low: unbounded
            // decodeStream of a remote thumbnail is an OOM vector).
            val bmp = FileActions.fetchBoundedBitmap(url, 720)
            if (bmp != null) runOnUiThread {
                if (!isFinishing && !isDestroyed) {
                    thumbView.setImageBitmap(bmp); thumbView.visibility = View.VISIBLE
                }
            }
        }.start()
    }

    private fun startDownload() {
        val effectivePreset = if (downloadType == "audio") "audio" else preset
        val req = JSONObject()
            .put("kind", kind)
            .put("url", link)
            .put("preset", effectivePreset)
        // Real title/thumbnail ride along so Home card, history and
        // the notification show them from the first second.
        if (probedTitle.isNotEmpty()) req.put("title", probedTitle)
        if (probedThumb.isNotEmpty()) req.put("thumbnail", probedThumb)
        if (downloadType == "playlist" && entryUrls.size > 1) {
            req.put("entries", JSONArray(entryUrls))
        } else if (kind == "media") {
            // Real probed quality: selector carries its audio leg.
            selectedOption?.let { o ->
                req.put("format_selector", o.selector)
                if (o.formatIds.isNotEmpty()) req.put("format_ids", JSONArray(o.formatIds))
                if (o.merge) req.put("merge_output_format", "mp4")
            }
        }
        if (fileHost) req.put("file_host", true)
        // .torrent file path: the in-app sheet inspects it (needs bytes).
        if (kind == "torrent" && !link.startsWith("magnet:", true) &&
            !link.startsWith("http", true)
        ) {
            openMain(link); finish(); return
        }
        // Persist until MainActivity consumes it, start the FGS
        // while still foreground (background FGS starts are blocked
        // on Android 12+; without it the process can be killed when
        // we return to the previous app), then hand to the core.
        // Never silent: any failure toasts and keeps the sheet open.
        try {
            if (::startButton.isInitialized) {
                startButton.isEnabled = false
                startButton.text = "Starting…"
            }
            var request = "getrixquick:$req"
            if (!isValidQuickRequest(this, request)) {
                // A probed format id outside the safe charset must
                // not dead-end Start: drop the selector and let the
                // preset choose, then re-validate.
                req.remove("format_selector")
                req.remove("format_ids")
                req.remove("merge_output_format")
                request = "getrixquick:$req"
            }
            check(isValidQuickRequest(this, request)) { "invalid quick request" }
            prefs.edit()
                .putString("pendingQuickStart", request)
                .putLong("pendingQuickStartAt", System.currentTimeMillis())
                .apply()
            GetrixBridge.appContext = applicationContext
            // Never log the URL (signed/private links) to logcat.
            android.util.Log.i("GetrixQuick", "start kind=$kind preset=$effectivePreset")
            runCatching {
                GetrixDownloadService.update(
                    this, probedTitle.ifEmpty { "Downloading" }, -1, false,
                    "Starting…", probedThumb,
                )
            }.onFailure { android.util.Log.w("GetrixQuick", "FGS start failed", it) }
            if (GetrixBridge.coreRunning) {
                // WARM (1.0.4): Rust core already running in this
                // process — hand the request to its poller directly.
                // MainActivity is never launched, so finishing this
                // sheet returns straight to TikTok / the previous app.
                GetrixBridge.emitLink(request, "quick-share")
            } else {
                // COLD: MainActivity must boot the Tauri/Rust core.
                // It detects the quick extra before first paint,
                // stays transparent and moveTaskToBack immediately.
                // No request in the intent extra: MainActivity is
                // exported, so an extra would let any app forge a
                // quick-start. It reads the private-prefs copy.
                val intent = Intent(this, MainActivity::class.java).apply {
                    action = Intent.ACTION_MAIN
                    addFlags(
                        Intent.FLAG_ACTIVITY_NEW_TASK or
                            Intent.FLAG_ACTIVITY_CLEAR_TOP or
                            Intent.FLAG_ACTIVITY_NO_ANIMATION,
                    )
                }
                startActivity(intent)
            }
            Toast.makeText(this, "Download started in Getrix", Toast.LENGTH_SHORT).show()
            finish()
        } catch (t: Throwable) {
            android.util.Log.e("GetrixQuick", "start failed", t)
            Toast.makeText(
                this,
                "Couldn't start the download — tap Start to retry.",
                Toast.LENGTH_SHORT,
            ).show()
            if (::startButton.isInitialized) {
                startButton.isEnabled = true
                startButton.text = "Start download"
            }
        }
    }

    private fun openMain(l: String) {
        // Hand the link over via private prefs: an ACTION_SEND extra
        // to the exported MainActivity would be forgeable by any
        // app, and MainActivity now forwards unconsented SEND text
        // back to this sheet.
        prefs.edit()
            .putString("pendingOpenLink", l)
            .putLong("pendingOpenLinkAt", System.currentTimeMillis())
            .apply()
        val intent = Intent(this, MainActivity::class.java).apply {
            action = Intent.ACTION_MAIN
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        }
        startActivity(intent)
    }

    companion object {
        private const val MAX_ENTRIES = 100
        private const val MAX_URL_CHARS = 4096
        private val PRESET = Regex("^[a-z0-9]{1,16}$")
        private val FORMAT_ID = Regex("^[A-Za-z0-9._+\\-/]{1,128}$")

        internal fun isHttpUrl(l: String): Boolean {
            if (l.length > MAX_URL_CHARS) return false
            val uri = runCatching { Uri.parse(l) }.getOrNull() ?: return false
            val scheme = uri.scheme?.lowercase()
            return (scheme == "http" || scheme == "https") && !uri.host.isNullOrEmpty()
        }

        /** Links the sheet may present: http(s), magnet, or a
         *  .torrent copy our own intake just made. */
        internal fun isSheetLink(context: android.content.Context, l: String): Boolean =
            isHttpUrl(l) ||
                (l.startsWith("magnet:?", ignoreCase = true) && l.length <= MAX_URL_CHARS) ||
                ShareIntake.isIncomingTorrentPath(context, l)

        /**
         * Validate a `getrixquick:{json}` request before it is
         * executed by the core. Re-checked in MainActivity when it
         * consumes the persisted copy, so a tampered/forged request
         * (scheme injection, Play-blocked media host, unbounded
         * playlist, hostile format selector) never reaches Rust.
         */
        internal fun isValidQuickRequest(
            context: android.content.Context,
            request: String,
        ): Boolean {
            if (!request.startsWith("getrixquick:") || request.length > 64 * 1024) {
                return false
            }
            val req = runCatching {
                JSONObject(request.removePrefix("getrixquick:"))
            }.getOrNull() ?: return false
            val kind = req.optString("kind")
            if (kind !in setOf("media", "direct", "torrent")) return false
            val url = req.optString("url")
            if (!isSheetLink(context, url)) return false
            if (kind == "media" && !isHttpUrl(url)) return false
            if (!PRESET.matches(req.optString("preset", "best"))) return false
            val isPlay = BuildConfig.FLAVOR_NAME == "play"
            if (isPlay && kind == "media") {
                val host = (Uri.parse(url).host ?: "").lowercase().removePrefix("www.")
                if (PLAY_ALLOWED_HOSTS.none { host == it || host.endsWith(".$it") }) {
                    return false
                }
            }
            req.optJSONArray("entries")?.let { entries ->
                if (entries.length() > MAX_ENTRIES) return false
                for (i in 0 until entries.length()) {
                    val entry = entries.optString(i)
                    if (!isHttpUrl(entry)) return false
                    if (isPlay) {
                        val host = (Uri.parse(entry).host ?: "")
                            .lowercase().removePrefix("www.")
                        if (PLAY_ALLOWED_HOSTS.none {
                                host == it || host.endsWith(".$it")
                            }
                        ) {
                            return false
                        }
                    }
                }
            }
            val selector = req.optString("format_selector")
            if (selector.isNotEmpty() && !FORMAT_ID.matches(selector)) return false
            req.optJSONArray("format_ids")?.let { ids ->
                if (ids.length() > 4) return false
                for (i in 0 until ids.length()) {
                    if (!FORMAT_ID.matches(ids.optString(i))) return false
                }
            }
            val merge = req.optString("merge_output_format")
            if (merge.isNotEmpty() && merge != "mp4") return false
            if (req.optString("title").length > 500) return false
            val thumb = req.optString("thumbnail")
            if (thumb.isNotEmpty() && !isHttpUrl(thumb)) return false
            return true
        }
        private val DIRECT_EXT = Regex(
            """\.(zip|rar|7z|tar|gz|bz2|xz|iso|img|dmg|pkg|exe|msi|apk|aab|deb|rpm|appimage|pdf|epub|mobi|docx?|xlsx?|pptx?|csv|txt|mp3|flac|wav|ogg|m4a|mp4|mkv|webm|mov|avi|jpg|jpeg|png|gif|webp|svg|bin|dat|ova|vmdk|qcow2)$""",
            RegexOption.IGNORE_CASE,
        )
        // File-host share pages: direct/grabber flow, never media.
        private val FILE_HOSTS = listOf(
            "mediafire.com", "dropbox.com", "dropboxusercontent.com",
            "drive.google.com", "docs.google.com", "gofile.io",
        )
        // Full flavor extra yt-dlp media sites beyond the Play list.
        private val FULL_MEDIA_HOSTS = listOf(
            "youtube.com", "youtu.be", "youtube-nocookie.com", "twitch.tv",
            "soundcloud.com", "dailymotion.com", "dai.ly", "bilibili.com",
            "nicovideo.jp", "bandcamp.com", "mixcloud.com", "kick.com",
            "wistia.com", "brightcove.com",
        )
        // Mirror of crates/dm-media PLAY_SAFE_ALLOWED_HOSTS (32 platforms).
        private val PLAY_ALLOWED_HOSTS = listOf(
            "facebook.com", "fb.watch", "fb.com", "instagram.com", "threads.net",
            "threads.com", "tiktok.com", "vm.tiktok.com", "x.com", "twitter.com",
            "t.co", "reddit.com", "redd.it", "pinterest.com", "pinterest.co.uk",
            "pinterest.ca", "pinterest.de", "pinterest.fr", "pinterest.es",
            "pinterest.it", "pinterest.com.au", "pin.it", "vimeo.com", "tumblr.com",
            "imgur.com", "flickr.com", "flic.kr", "streamable.com", "archive.org",
            "wikimedia.org", "peertube.social", "tilvids.com", "diode.zone",
            "makertube.net", "spectra.video", "tube.tchncs.de", "video.blender.org",
            "peertube.wtf", "video.hardlimit.com", "rumble.com", "odysee.com",
            "lbry.tv", "linkedin.com", "lnkd.in", "snapchat.com", "bsky.app",
            "mastodon.social", "mastodon.online", "mstdn.social", "fosstodon.org",
            "hachyderm.io", "pixelfed.social", "pixelfed.de", "pixelfed.art",
            "pixelfed.online", "giphy.com", "tenor.com", "9gag.com", "ifunny.co",
            "coub.com", "likee.video", "vk.com", "vkvideo.ru", "weibo.com",
            "douyin.com", "audius.co",
        )
        private val PLATFORM_NAMES = mapOf(
            "facebook.com" to "Facebook", "fb.watch" to "Facebook",
            "instagram.com" to "Instagram", "threads.net" to "Threads",
            "tiktok.com" to "TikTok", "x.com" to "X (Twitter)",
            "twitter.com" to "X (Twitter)", "reddit.com" to "Reddit",
            "pinterest.com" to "Pinterest", "pin.it" to "Pinterest",
            "vimeo.com" to "Vimeo", "tumblr.com" to "Tumblr",
            "imgur.com" to "Imgur", "flickr.com" to "Flickr",
            "streamable.com" to "Streamable", "archive.org" to "Archive.org",
            "wikimedia.org" to "Wikimedia Commons", "rumble.com" to "Rumble",
            "odysee.com" to "Odysee", "linkedin.com" to "LinkedIn",
            "snapchat.com" to "Snapchat", "bsky.app" to "Bluesky",
            "mastodon.social" to "Mastodon", "pixelfed.social" to "Pixelfed",
            "giphy.com" to "Giphy", "tenor.com" to "Tenor", "9gag.com" to "9GAG",
            "ifunny.co" to "iFunny", "coub.com" to "Coub", "likee.video" to "Likee",
            "vk.com" to "VK", "weibo.com" to "Weibo", "douyin.com" to "Douyin",
            "audius.co" to "Audius", "youtube.com" to "YouTube", "youtu.be" to "YouTube",
        )
    }
}
