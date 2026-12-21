package com.getrix.app

import android.content.Context

/**
 * yt-dlp embedding contract. Implemented per flavor:
 *  - full: Chaquopy CPython + bundled zipapp, self-update allowed,
 *    YouTube enabled, QuickJS native lib for JS challenges.
 *  - play: same pinned zipapp in the AAB, NO self-update, YouTube
 *    hosts rejected here AND blocked at compile time in Rust
 *    (feature "play-safe") — this check is defense-in-depth only.
 */
interface YtDlpRunner {
    fun version(context: Context): String
    /** Run yt-dlp with args (no shell). Returns (exitCode, combinedOutput). Blocking; call off-main. */
    fun run(context: Context, args: List<String>): Pair<Int, String>

    /** As run(), plus combined output appended to logFile as produced ("" = none). */
    fun run(context: Context, args: List<String>, logFile: String): Pair<Int, String> =
        run(context, args)
}

object YtDlp {
    // Flavor source set provides the impl (src/full, src/play).
    val runner: YtDlpRunner by lazy { createYtDlpRunner() }
}

// createYtDlpRunner() is defined once per flavor source set (src/full, src/play);
// exactly one flavor compiles per variant, so no expect/actual needed.
