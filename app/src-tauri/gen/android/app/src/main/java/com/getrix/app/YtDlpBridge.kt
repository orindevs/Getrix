package com.getrix.app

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
