package com.getrix.orin

import android.content.Context
import com.chaquo.python.Python
import com.chaquo.python.android.AndroidPlatform
import java.io.File

/**
 * Chaquopy-backed runner: CPython 3.12 in-process, official yt-dlp
 * zipapp bundled as an asset (zip is importable via sys.path; see
 * src/main/python/yt_dlp_runner.py). Subclasses set the flavor policy:
 * Play always executes the bundled pinned copy; Full may execute a
 * checksum-verified self-update (YtDlpUpdater, with rollback).
 * All calls blocking — off-main only.
 */
abstract class ChaquopyYtDlpRunner(
    private val youtubeEnabled: Boolean,
    private val selfUpdateAllowed: Boolean,
) : YtDlpRunner {

    /** Active zipapp for this flavor. Caller holds RUN_LOCK. */
    private fun zipapp(context: Context): File {
        if (!Python.isStarted()) Python.start(AndroidPlatform(context.applicationContext))
        return YtDlpUpdater.activeZipapp(context, selfUpdateAllowed)
    }

    private fun versionOf(context: Context, zip: File): String {
        if (!Python.isStarted()) Python.start(AndroidPlatform(context.applicationContext))
        val mod = Python.getInstance().getModule("yt_dlp_runner")
        return mod.callAttr("yt_dlp_version", zip.absolutePath).toString()
    }

    override fun version(context: Context): String = synchronized(RUN_LOCK) {
        versionOf(context, zipapp(context))
    }

    override fun run(context: Context, args: List<String>): Pair<Int, String> =
        run(context, args, "")

    override fun run(
        context: Context,
        args: List<String>,
        logFile: String,
    ): Pair<Int, String> = synchronized(RUN_LOCK) {
        // Chaquopy yt-dlp mutates interpreter-global state (sys.argv,
        // redirected stdout/stderr): every run serializes on RUN_LOCK
        // (Rust holds its own lock too; this covers non-Rust callers).
        if (!youtubeEnabled && args.any { isYouTubeUrl(it) }) {
            return@synchronized 1 to "YouTube downloads are not available in this build."
        }
        val zip = zipapp(context)
        val mod = Python.getInstance().getModule("yt_dlp_runner")
        // Python returns [exit_code, output]; logFile gets a live tee.
        val result = mod.callAttr(
            "yt_dlp_run", zip.absolutePath, args.toTypedArray(), logFile,
        ).asList()
        result[0].toInt() to result[1].toString()
    }

    val canSelfUpdate: Boolean get() = selfUpdateAllowed

    // ---- yt-dlp self-update (Full only; Play stays pinned) ---------

    override fun updateStatusJson(context: Context): String =
        YtDlpUpdater.statusJson(context, selfUpdateAllowed)

    override fun updateNowJson(context: Context, force: Boolean): String {
        if (!selfUpdateAllowed) return updateStatusJson(context)
        // Download + verify outside RUN_LOCK (a slow network must not
        // block media probes); only the swap takes the lock, so the
        // zip is never replaced underneath a running yt-dlp. The
        // smoke test runs the staged zip under the lock because it
        // mutates interpreter-global state like any other run.
        val smoke: (File) -> String = { staged ->
            synchronized(RUN_LOCK) { versionOf(context, staged) }
        }
        return when (val result =
            YtDlpUpdater.checkAndStage(context, true, force, smoke)) {
            is YtDlpUpdater.CheckResult.Ready -> synchronized(RUN_LOCK) {
                YtDlpUpdater.commit(context, true, result.prepared)
            }
            else -> updateStatusJson(context)
        }
    }

    override fun rollbackJson(context: Context): String =
        synchronized(RUN_LOCK) {
            YtDlpUpdater.rollback(context, selfUpdateAllowed)
        }

    override fun setAutoUpdateJson(context: Context, enabled: Boolean): String {
        if (selfUpdateAllowed) YtDlpUpdater.setAutoUpdateEnabled(context, enabled)
        return updateStatusJson(context)
    }

    override fun maybeAutoUpdate(context: Context) {
        if (!selfUpdateAllowed) return
        val smoke: (File) -> String = { staged ->
            synchronized(RUN_LOCK) { versionOf(context, staged) }
        }
        YtDlpUpdater.maybeAutoUpdate(
            context, true, smoke,
        ) { commit -> synchronized(RUN_LOCK) { commit() } }
    }

    companion object {
        private val RUN_LOCK = Any()
    }

    private fun isYouTubeUrl(s: String): Boolean {
        val host = runCatching { java.net.URI(s).host?.lowercase() }.getOrNull() ?: return false
        return host == "youtu.be" || host.endsWith("youtube.com") || host.endsWith("youtube-nocookie.com")
    }
}
