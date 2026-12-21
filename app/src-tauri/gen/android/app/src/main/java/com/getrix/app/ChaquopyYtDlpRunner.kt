package com.getrix.app

import android.content.Context
import com.chaquo.python.Python
import com.chaquo.python.android.AndroidPlatform
import java.io.File

/**
 * Chaquopy-backed runner: CPython 3.12 in-process, official yt-dlp
 * zipapp bundled as an asset and copied to private storage on first
 * use (zip is importable via sys.path; see src/main/python/yt_dlp_runner.py).
 * Subclasses set the flavor policy. All calls blocking — off-main only.
 */
abstract class ChaquopyYtDlpRunner(
    private val youtubeEnabled: Boolean,
    private val selfUpdateAllowed: Boolean,
) : YtDlpRunner {

    @Synchronized
    private fun zipapp(context: Context): File {
        if (!Python.isStarted()) Python.start(AndroidPlatform(context.applicationContext))
        val dir = File(context.filesDir, "yt-dlp").apply { mkdirs() }
        // Full flavor self-update replaces this file after signature/hash
        // verification (TODO Phase 2, with rollback to the bundled copy).
        val zip = File(dir, "yt-dlp.zip")
        if (!zip.exists() || zip.length() == 0L) {
            val tmp = File(dir, "yt-dlp.zip.tmp")
            context.assets.open("yt-dlp").use { input ->
                tmp.outputStream().use { input.copyTo(it) }
            }
            if (!tmp.renameTo(zip)) tmp.copyTo(zip, overwrite = true)
        }
        return zip
    }

    override fun version(context: Context): String = synchronized(RUN_LOCK) {
        val zip = zipapp(context)
        val mod = Python.getInstance().getModule("yt_dlp_runner")
        mod.callAttr("yt_dlp_version", zip.absolutePath).toString()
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

    companion object {
        private val RUN_LOCK = Any()
    }

    private fun isYouTubeUrl(s: String): Boolean {
        val host = runCatching { java.net.URI(s).host?.lowercase() }.getOrNull() ?: return false
        return host == "youtu.be" || host.endsWith("youtube.com") || host.endsWith("youtube-nocookie.com")
    }
}
