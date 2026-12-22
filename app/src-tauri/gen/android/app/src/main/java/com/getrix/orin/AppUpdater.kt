package com.getrix.orin

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.content.FileProvider
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL

/**
 * GitHub release update checker (orindevs/Getrix).
 *
 * - Auto-check on app open (MainActivity) + a periodic JobScheduler job
 *   (framework equivalent of WorkManager periodic work; no extra dep).
 * - Newer release -> notification with changelog snippet, once per version.
 * - Full flavor: download the signed APK asset and hand it to the system
 *   installer. Play flavor: report only — updates come via Google Play.
 * - Version compare is numeric segment-wise (v0.1.0 == 0.1.0).
 */
object AppUpdater {
    private const val PREFS = "getrix_app_update"
    private const val API = "https://api.github.com/repos/orindevs/Getrix/releases/latest"
    private const val CHANNEL = "getrix_updates"
    private const val JOB_ID = 4711
    @Volatile private var checking = false

    private fun prefs(c: Context) = c.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    fun autoEnabled(c: Context): Boolean = prefs(c).getBoolean("auto", true)
    private fun isPlay(c: Context): Boolean = !c.packageName.endsWith(".full") // Play=com.getrix.orin, Full=com.getrix.orin.full

    fun currentVersion(c: Context): String = try {
        c.packageManager.getPackageInfo(c.packageName, 0).versionName ?: "0.0.0"
    } catch (_: PackageManager.NameNotFoundException) { "0.0.0" }

    private fun segments(v: String): List<Int> =
        v.trim().removePrefix("v").removePrefix("V")
            .split(".", "-", "_").map { it.takeWhile(Char::isDigit).toIntOrNull() ?: 0 }

    fun isNewer(latest: String, current: String): Boolean {
        val a = segments(latest); val b = segments(current)
        for (i in 0 until maxOf(a.size, b.size)) {
            val x = a.getOrElse(i) { 0 }; val y = b.getOrElse(i) { 0 }
            if (x != y) return x > y
        }
        return false
    }

    private fun fetchLatest(): JSONObject {
        val conn = URL(API).openConnection() as HttpURLConnection
        conn.connectTimeout = 10_000; conn.readTimeout = 15_000
        conn.setRequestProperty("Accept", "application/vnd.github+json")
        conn.setRequestProperty("User-Agent", "Getrix-Android")
        try {
            if (conn.responseCode != 200) throw IllegalStateException("GitHub returned ${conn.responseCode}")
            return JSONObject(conn.inputStream.bufferedReader().readText())
        } finally { conn.disconnect() }
    }

    /** Blocking check; returns status JSON and notifies once per version. */
    fun check(c: Context, notify: Boolean): JSONObject {
        val ctx = c.applicationContext
        val rel = fetchLatest()
        val tag = rel.optString("tag_name")
        val body = rel.optString("body")
        val htmlUrl = rel.optString("html_url")
        val want = if (isPlay(ctx)) "play-release.apk" else "full-release.apk"
        var apkUrl = ""; var apkSize = 0L
        val assets = rel.optJSONArray("assets")
        if (assets != null) for (i in 0 until assets.length()) {
            val a = assets.optJSONObject(i) ?: continue
            if (a.optString("name").endsWith(want)) {
                apkUrl = a.optString("browser_download_url"); apkSize = a.optLong("size")
            }
        }
        val current = currentVersion(ctx)
        val newer = tag.isNotEmpty() && isNewer(tag, current)
        prefs(ctx).edit()
            .putString("latest", tag).putString("changelog", body.take(4000))
            .putString("htmlUrl", htmlUrl).putString("apkUrl", apkUrl)
            .putLong("apkSize", apkSize).putLong("lastCheckAt", System.currentTimeMillis())
            .remove("lastError").apply()
        if (newer && notify && prefs(ctx).getString("notified", "") != tag) {
            prefs(ctx).edit().putString("notified", tag).apply()
            notifyUpdate(ctx, tag, body)
        }
        return statusJson(ctx)
    }

    fun statusJson(c: Context): JSONObject {
        val ctx = c.applicationContext; val p = prefs(ctx)
        val latest = p.getString("latest", "") ?: ""
        return JSONObject()
            .put("available", true)
            .put("currentVersion", currentVersion(ctx))
            .put("latestVersion", latest.removePrefix("v"))
            .put("updateAvailable", latest.isNotEmpty() && isNewer(latest, currentVersion(ctx)))
            .put("changelog", p.getString("changelog", "") ?: "")
            .put("htmlUrl", p.getString("htmlUrl", "") ?: "")
            .put("apkSize", p.getLong("apkSize", 0))
            .put("autoCheck", autoEnabled(ctx))
            .put("playFlavor", isPlay(ctx))
            .put("lastCheckAt", p.getLong("lastCheckAt", 0))
            .put("lastError", p.getString("lastError", null))
    }

    private fun recordError(c: Context, t: Throwable) {
        prefs(c).edit().putString("lastError", t.message ?: t.javaClass.simpleName).apply()
    }

    /** Fire-and-forget check on app open + schedule the periodic job. */
    fun onAppOpen(c: Context) {
        val ctx = c.applicationContext
        schedulePeriodic(ctx)
        if (!autoEnabled(ctx) || checking) return
        checking = true
        Thread({
            try { check(ctx, notify = true) } catch (t: Throwable) { recordError(ctx, t) }
            finally { checking = false }
        }, "getrix-app-update").apply { isDaemon = true }.start()
    }

    fun schedulePeriodic(c: Context) {
        val ctx = c.applicationContext
        val scheduler = ctx.getSystemService(Context.JOB_SCHEDULER_SERVICE) as? JobScheduler ?: return
        if (scheduler.getPendingJob(JOB_ID) != null) return
        val job = JobInfo.Builder(JOB_ID, ComponentName(ctx, UpdateCheckJobService::class.java))
            .setPeriodic(24L * 60 * 60 * 1000)
            .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
            .setPersisted(true)
            .build()
        runCatching { scheduler.schedule(job) }
    }

    private fun notifyUpdate(c: Context, tag: String, changelog: String) {
        val nm = c.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
        if (Build.VERSION.SDK_INT >= 26) {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, "App updates", NotificationManager.IMPORTANCE_DEFAULT))
        }
        val open = Intent(c, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        val pi = PendingIntent.getActivity(
            c, 4712, open, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
        val snippet = changelog.lineSequence().map { it.trim().trim('#', ' ') }
            .firstOrNull { it.isNotEmpty() } ?: "A new Getrix version is available."
        val notif = NotificationCompat.Builder(c, CHANNEL)
            .setSmallIcon(android.R.drawable.stat_sys_download_done)
            .setContentTitle("Getrix $tag available")
            .setContentText(snippet.take(140))
            .setStyle(NotificationCompat.BigTextStyle().bigText(changelog.take(800)))
            .setContentIntent(pi).setAutoCancel(true).build()
        runCatching { nm.notify(4712, notif) }
    }

    /** Full flavor: download the APK asset, then open the installer.
     *  Blocking — call off the main thread. */
    fun downloadAndInstall(c: Context): JSONObject {
        val ctx = c.applicationContext
        if (isPlay(ctx)) throw IllegalStateException("Play version updates through Google Play.")
        if (prefs(ctx).getString("apkUrl", "").isNullOrEmpty()) check(ctx, notify = false)
        val url = prefs(ctx).getString("apkUrl", "") ?: ""
        if (url.isEmpty()) throw IllegalStateException("No APK asset in the latest release.")
        val dir = File(ctx.cacheDir, "updates").apply { mkdirs() }
        val out = File(dir, "getrix-update.apk")
        val conn = URL(url).openConnection() as HttpURLConnection
        conn.connectTimeout = 15_000; conn.readTimeout = 60_000
        conn.setRequestProperty("User-Agent", "Getrix-Android")
        try {
            if (conn.responseCode !in 200..299) {
                throw IllegalStateException("Download returned ${conn.responseCode}")
            }
            conn.inputStream.use { input -> out.outputStream().use { input.copyTo(it) } }
        } finally { conn.disconnect() }
        val uri: Uri = FileProvider.getUriForFile(ctx, "${ctx.packageName}.fileprovider", out)
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, "application/vnd.android.package-archive")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        ctx.startActivity(intent)
        return statusJson(ctx).put("installerOpened", true)
    }

    // ---- JNI entry points (Rust dm-media android.rs shape) ----
    @JvmStatic fun statusJsonBridge(context: Context): String =
        runCatching { statusJson(context).toString() }
            .getOrElse { JSONObject().put("available", false).put("lastError", it.message).toString() }

    @JvmStatic fun checkNowJson(context: Context): String = try {
        check(context, notify = true).toString()
    } catch (t: Throwable) {
        recordError(context, t); statusJson(context).toString()
    }

    @JvmStatic fun downloadJson(context: Context): String = try {
        downloadAndInstall(context).toString()
    } catch (t: Throwable) {
        recordError(context, t); statusJson(context).put("lastError", t.message).toString()
    }

    @JvmStatic fun setAutoJson(context: Context, enabled: String): String {
        prefs(context).edit().putBoolean("auto", enabled == "1").apply()
        if (enabled == "1") schedulePeriodic(context)
        return statusJson(context).toString()
    }
}

/** Periodic background update check (24 h, network required). */
class UpdateCheckJobService : JobService() {
    override fun onStartJob(params: JobParameters?): Boolean {
        if (!AppUpdater.autoEnabled(this)) return false
        Thread({
            runCatching { AppUpdater.check(this, notify = true) }
            jobFinished(params, false)
        }, "getrix-update-job").apply { isDaemon = true }.start()
        return true
    }
    override fun onStopJob(params: JobParameters?): Boolean = true
}
