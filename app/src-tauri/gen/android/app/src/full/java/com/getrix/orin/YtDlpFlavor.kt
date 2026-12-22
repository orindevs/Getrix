package com.getrix.orin

/** Full (GitHub APK): YouTube on, yt-dlp self-update allowed, QuickJS bundled. */
internal fun createYtDlpRunner(): YtDlpRunner =
    object : ChaquopyYtDlpRunner(youtubeEnabled = true, selfUpdateAllowed = true) {}
