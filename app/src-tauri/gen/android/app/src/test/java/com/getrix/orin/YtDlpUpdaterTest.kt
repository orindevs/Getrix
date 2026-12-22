package com.getrix.orin

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

class YtDlpUpdaterTest {
    @Test
    fun compareVersionsIsSegmentWise() {
        assertTrue(YtDlpUpdater.compareVersions("2026.12.12", "2026.12.06") > 0)
        assertTrue(YtDlpUpdater.compareVersions("2026.12.06", "2026.12.12") < 0)
        assertEquals(0, YtDlpUpdater.compareVersions("2026.12.12", "2026.12.12"))
        assertTrue(YtDlpUpdater.compareVersions("2027.01.01", "2026.12.31") > 0)
        assertTrue(YtDlpUpdater.compareVersions("2026.12.12.1", "2026.12.12") > 0)
    }

    @Test
    fun parseChecksumMatchesExactAssetOnly() {
        val sums = """
            ${"a".repeat(64)}  yt-dlp.exe
            ${"b".repeat(64)}  yt-dlp
            ${"c".repeat(64)}  yt-dlp_macos
        """.trimIndent()
        assertEquals("b".repeat(64), YtDlpUpdater.parseChecksum(sums, "yt-dlp"))
        assertNull(YtDlpUpdater.parseChecksum(sums, "yt-dlp_linux"))
        assertNull(YtDlpUpdater.parseChecksum("not a sums file", "yt-dlp"))
        // Binary-mode marker and uppercase hex are accepted.
        assertEquals(
            "d".repeat(64),
            YtDlpUpdater.parseChecksum("${"D".repeat(64)} *yt-dlp", "yt-dlp"),
        )
    }

    @Test
    fun sha256MatchesKnownVector() {
        assertEquals(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            YtDlpUpdater.sha256("abc".toByteArray()),
        )
    }

    @Test
    fun zipVersionReadsEmbeddedVersion() {
        val zip = File.createTempFile("ytdlp-test", ".zip")
        try {
            ZipOutputStream(zip.outputStream()).use { out ->
                out.putNextEntry(ZipEntry("yt_dlp/version.py"))
                out.write("__version__ = '2026.12.12'\n".toByteArray())
                out.closeEntry()
            }
            assertEquals("2026.12.12", YtDlpUpdater.zipVersion(zip))
        } finally {
            zip.delete()
        }
        assertNull(YtDlpUpdater.zipVersion(File("/nonexistent/yt-dlp.zip")))
    }
}
