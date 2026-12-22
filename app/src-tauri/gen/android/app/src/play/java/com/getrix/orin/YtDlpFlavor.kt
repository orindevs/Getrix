package com.getrix.orin

/**
 * Play: yt-dlp pinned in the AAB (no self-update, no runtime code
 * download), YouTube rejected here and blocked at compile time in Rust
 * (Cargo feature "play-safe"). No QuickJS/PO-token code in this flavor.
 */
internal fun createYtDlpRunner(): YtDlpRunner =
    object : ChaquopyYtDlpRunner(youtubeEnabled = false, selfUpdateAllowed = false) {}
