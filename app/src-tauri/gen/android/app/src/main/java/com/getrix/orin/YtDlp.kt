package com.getrix.orin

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

    // yt-dlp self-update (Full flavor only; Play implementations must
    // keep the pinned defaults below / report pinned in status).
    // All blocking, off-main only; results are status JSON for the UI.
    fun updateStatusJson(context: Context): String =
        """{"available":true,"selfUpdateAllowed":false,"pinned":true}"""

    /** Manual check+install (force) or throttled check. Status JSON. */
    fun updateNowJson(context: Context, force: Boolean): String =
        updateStatusJson(context)

    /** Roll back to the previous/bundled copy. Status JSON. */
    fun rollbackJson(context: Context): String = updateStatusJson(context)

    fun setAutoUpdateJson(context: Context, enabled: Boolean): String =
        updateStatusJson(context)

    /** Throttled background auto-update; no-op when pinned/disabled. */
    fun maybeAutoUpdate(context: Context) {}
}

object YtDlp {
    // Flavor source set provides the impl (src/full, src/play).
    val runner: YtDlpRunner by lazy { createYtDlpRunner() }
}

// createYtDlpRunner() is defined once per flavor source set (src/full, src/play);
// exactly one flavor compiles per variant, so no expect/actual needed.
