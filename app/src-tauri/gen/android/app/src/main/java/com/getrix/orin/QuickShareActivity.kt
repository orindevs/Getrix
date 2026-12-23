package com.getrix.orin

import android.app.Activity
import android.content.Intent
import android.content.res.Configuration
import android.graphics.BitmapFactory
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
        if (link.isEmpty()) { finish(); return }
        kind = classify(link)
        preset = prefs.getString("defaultQuality", "best") ?: "best"
        if (preset == "audio") { downloadType = "audio" }

        // Quick download settings (mirrored from the app by MainActivity):
        // disabled -> old behaviour (open Getrix); auto-start -> start now.
        if (!prefs.getBoolean("enabled", true)) { openMain(link); finish(); return }
        blocked = kind == "media" && BuildConfig.FLAVOR_NAME == "play" && !playAllowed(link)
        if (!blocked && prefs.getBoolean("autoStart", false)) { startDownload(); return }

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
            statusView.text = when (kind) {
                "torrent" -> "Torrent · peers and trackers can see your IP address."
                "direct" -> "Direct file download."
                else -> "Ready to download."
            }
        }
    }

    private fun classify(l: String): String = when {
        l.startsWith("magnet:", true) || l.contains(".torrent", true) -> "torrent"
        DIRECT_EXT.containsMatchIn(Uri.parse(l).path ?: "") -> "direct"
        else -> "media"
    }

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()

    private fun rounded(bg: Int, radius: Int, stroke: Int? = null): GradientDrawable =
        GradientDrawable().apply {
            setColor(bg); cornerRadius = dp(radius).toFloat()
            if (stroke != null) setStroke(dp(1), stroke)
        }

    private fun chip(label: String, selected: Boolean, onClick: () -> Unit): Button =
        Button(this).apply {
            text = label; isAllCaps = false; textSize = 14f
            setTextColor(if (selected) Color.rgb(0x20, 0x15, 0x03) else ink)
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

    private fun label(text: String): TextView = TextView(this).apply {
        this.text = text; textSize = 13f; setTextColor(muted)
        setPadding(0, dp(14), 0, dp(6))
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
        sheet.addView(TextView(this).apply {
            text = "Configure before download"; textSize = 20f
            typeface = Typeface.DEFAULT_BOLD; setTextColor(ink)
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
        }
        sheet.addView(subView)
        statusView = TextView(this).apply {
            text = "Checking link…"; textSize = 13f; setTextColor(muted)
            setPadding(0, dp(8), 0, 0)
        }
        sheet.addView(statusView)

        if (kind == "media") {
            sheet.addView(label("•  Download type"))
            typeRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
            sheet.addView(typeRow)
            renderTypeRow()
            sheet.addView(label("Quality"))
            qualityRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
            sheet.addView(qualityRow)
            renderQualityRow()
        }
        val saveName = getSharedPreferences("getrix_storage", MODE_PRIVATE)
            .getString("tree_name", null)
        sheet.addView(label("Save to"))
        sheet.addView(TextView(this).apply {
            text = saveName ?: "Downloads/Getrix"; textSize = 14f; setTextColor(ink)
        })

        startButton = Button(this).apply {
            text = "Start download"; isAllCaps = false; textSize = 16f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.rgb(0x20, 0x15, 0x03))
            background = rounded(amber, 16)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(54),
            ).apply { topMargin = dp(18) }
            setOnClickListener { startDownload() }
        }
        sheet.addView(startButton)
        sheet.addView(Button(this).apply {
            text = "Cancel"; isAllCaps = false; textSize = 15f; setTextColor(muted)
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
        typeRow.addView(chip("🎵  Audio", downloadType == "audio") {
            downloadType = "audio"; renderTypeRow(); renderQualityRow()
        })
        typeRow.addView(chip("🎬  Video", downloadType == "video") {
            downloadType = "video"; if (preset == "audio") preset = "best"
            renderTypeRow(); renderQualityRow()
        })
        if (entryUrls.size > 1) {
            typeRow.addView(chip("☰  Playlist (${entryUrls.size})", downloadType == "playlist") {
                downloadType = "playlist"; if (preset == "audio") preset = "best"
                renderTypeRow(); renderQualityRow()
            })
        }
    }

    private fun renderQualityRow() {
        if (!::qualityRow.isInitialized) return
        qualityRow.removeAllViews()
        if (downloadType == "audio") {
            qualityRow.addView(chip("Best audio", true) {})
            return
        }
        for ((id, text) in listOf("best" to "Best", "1080p" to "1080p", "720p" to "720p")) {
            qualityRow.addView(chip(text, preset == id) { preset = id; renderQualityRow() })
        }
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
                if (json == null) {
                    statusView.text = "Couldn't fetch preview — you can still start the download."
                    return@runOnUiThread
                }
                val entries = json.optJSONArray("entries")
                if (entries != null && entries.length() > 1) {
                    entryUrls = (0 until entries.length()).mapNotNull { i ->
                        val e = entries.optJSONObject(i) ?: return@mapNotNull null
                        e.optString("webpage_url").ifEmpty { e.optString("url") }
                            .takeIf { it.startsWith("http") }
                    }
                }
                json.optString("title").takeIf { it.isNotEmpty() }?.let { titleView.text = it }
                val extractor = json.optString("extractor_key")
                val duration = json.optLong("duration", 0)
                subView.text = listOf(
                    platformLabel(),
                    extractor.takeIf { it.isNotEmpty() && !it.equals("generic", true) },
                    if (duration > 0) "%d:%02d".format(duration / 60, duration % 60) else null,
                    if (entryUrls.size > 1) "${entryUrls.size} items" else null,
                ).filterNotNull().distinct().joinToString(" · ")
                val formatCount = json.optJSONArray("formats")?.length() ?: 0
                statusView.text = if (formatCount > 0) {
                    "Ready to download · $formatCount formats available."
                } else {
                    "Ready to download."
                }
                renderTypeRow()
                val thumb = json.optString("thumbnail")
                    .ifEmpty { json.optJSONArray("thumbnails")?.let {
                        it.optJSONObject(it.length() - 1)?.optString("url") ?: ""
                    } ?: "" }
                if (thumb.startsWith("http") && prefs.getBoolean("showThumbnail", true)) {
                    loadThumbnail(thumb)
                }
            }
        }.start()
    }

    private fun loadThumbnail(url: String) {
        Thread {
            try {
                val conn = URL(url).openConnection() as HttpURLConnection
                conn.connectTimeout = 8000; conn.readTimeout = 8000
                conn.setRequestProperty("User-Agent", "Mozilla/5.0 (Android) Getrix")
                val bmp = conn.inputStream.use { BitmapFactory.decodeStream(it) }
                if (bmp != null) runOnUiThread {
                    if (!isFinishing && !isDestroyed) {
                        thumbView.setImageBitmap(bmp); thumbView.visibility = View.VISIBLE
                    }
                }
            } catch (t: Throwable) { /* preview is optional */ }
        }.start()
    }

    private fun startDownload() {
        val effectivePreset = if (downloadType == "audio") "audio" else preset
        val req = JSONObject()
            .put("kind", kind)
            .put("url", link)
            .put("preset", effectivePreset)
        if (downloadType == "playlist" && entryUrls.size > 1) {
            req.put("entries", JSONArray(entryUrls))
        }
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
            prefs.edit().putString("pendingQuickStart", "getrixquick:$req").apply()
            android.util.Log.i("GetrixQuick", "start kind=$kind preset=$effectivePreset url=$link")
            runCatching {
                GetrixDownloadService.update(this, "Downloading", -1, false, "Starting…")
            }.onFailure { android.util.Log.w("GetrixQuick", "FGS start failed", it) }
            val intent = Intent(this, MainActivity::class.java).apply {
                action = Intent.ACTION_MAIN
                putExtra(EXTRA_QUICK_START, "getrixquick:$req")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            }
            startActivity(intent)
            Toast.makeText(this, "Download started in Getrix 🍍", Toast.LENGTH_LONG).show()
            finish()
        } catch (t: Throwable) {
            android.util.Log.e("GetrixQuick", "start failed", t)
            Toast.makeText(
                this,
                "Couldn't start the download — tap Start to retry.",
                Toast.LENGTH_LONG,
            ).show()
            if (::startButton.isInitialized) {
                startButton.isEnabled = true
                startButton.text = "Start download"
            }
        }
    }

    private fun openMain(l: String) {
        val intent = Intent(this, MainActivity::class.java).apply {
            action = Intent.ACTION_SEND; type = "text/plain"
            putExtra(Intent.EXTRA_TEXT, l)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        }
        startActivity(intent)
    }

    companion object {
        const val EXTRA_QUICK_START = "getrix_quick_start"
        private val DIRECT_EXT = Regex(
            """\.(zip|rar|7z|tar|gz|bz2|xz|iso|img|dmg|pkg|exe|msi|apk|aab|deb|rpm|appimage|pdf|epub|mobi|docx?|xlsx?|pptx?|csv|txt|mp3|flac|wav|ogg|m4a|mp4|mkv|webm|mov|avi|jpg|jpeg|png|gif|webp|svg|bin|dat|ova|vmdk|qcow2)$""",
            RegexOption.IGNORE_CASE,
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
