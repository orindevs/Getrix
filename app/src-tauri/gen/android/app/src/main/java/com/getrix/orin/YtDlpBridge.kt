package com.getrix.orin

import android.content.Context
import org.json.JSONObject

/**
 * JNI entry point called from Rust (crates/dm-media/src/android.rs):
 *   YtDlpBridge.runJson([Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;
 * Args are a yt-dlp argv (no shell); logFile is a streaming-log path
 * ("" = none) the Python tee appends combined output to as produced.
 * Returns JSON: {"code": <int>, "output": "<combined stdout+stderr>"}.
 * Blocking — Rust calls this off the main thread and serializes runs;
 * ChaquopyYtDlpRunner holds its own lock as defence in depth.
 */
object YtDlpBridge {
    @Volatile
    private var appContext: Context? = null

    @JvmStatic
    fun init(context: Context) {
        appContext = context.applicationContext
        // Full flavor only (runner no-ops when pinned): throttled
        // background yt-dlp auto-update, checksum-verified with
        // rollback. Fire-and-forget; failures land in status lastError.
        runCatching { YtDlp.runner.maybeAutoUpdate(context.applicationContext) }
    }

    // Settings > Media tools, called from Rust (dm-media android.rs)
    // with the (Context, String...) -> String JNI shape. Blocking;
    // Rust calls these off the main thread. Play returns pinned
    // status and never touches the network.

    @JvmStatic
    fun updateStatusJson(context: Context): String = try {
        YtDlp.runner.updateStatusJson(context.applicationContext)
    } catch (t: Throwable) {
        JSONObject().put("available", false)
            .put("lastError", t.message ?: t.javaClass.simpleName).toString()
    }

    @JvmStatic
    fun updateNowJson(context: Context): String = try {
        YtDlp.runner.updateNowJson(context.applicationContext, force = true)
    } catch (t: Throwable) {
        JSONObject().put("available", false)
            .put("lastError", t.message ?: t.javaClass.simpleName).toString()
    }

    @JvmStatic
    fun rollbackJson(context: Context): String = try {
        YtDlp.runner.rollbackJson(context.applicationContext)
    } catch (t: Throwable) {
        JSONObject().put("available", false)
            .put("lastError", t.message ?: t.javaClass.simpleName).toString()
    }

    /** arg: "1" enable auto-update, "0" disable (Full flavor only). */
    @JvmStatic
    fun setAutoUpdateJson(context: Context, enabled: String): String = try {
        YtDlp.runner.setAutoUpdateJson(
            context.applicationContext, enabled == "1",
        )
    } catch (t: Throwable) {
        JSONObject().put("available", false)
            .put("lastError", t.message ?: t.javaClass.simpleName).toString()
    }

    @JvmStatic
    fun runJson(args: Array<String>, logFile: String): String {
        val context = appContext
            ?: return reply(1, "yt-dlp bridge not initialised (no Android context yet)")
        val (code, output) = try {
            YtDlp.runner.run(context, args.toList(), logFile)
        } catch (t: Throwable) {
            1 to "yt-dlp bridge error: ${t.message ?: t.javaClass.simpleName}"
        }
        return reply(code, output)
    }

    private fun reply(code: Int, output: String): String =
        JSONObject().put("code", code).put("output", output).toString()
}
