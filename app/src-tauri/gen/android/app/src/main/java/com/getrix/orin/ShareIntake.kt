package com.getrix.orin

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import java.io.File

/**
 * Share/view intent intake. Manifest filters (gen/android):
 *  - ACTION_SEND text/plain (browser/YouTube share sheet) and
 *    ACTION_SEND application/x-bittorrent via EXTRA_STREAM
 *  - ACTION_VIEW magnet:/getrix:///.torrent (content)
 * .torrent content URIs are copied into cacheDir/incoming and the
 * absolute file path is queued for Rust (it cannot read content://).
 *
 * Security (audit 2026-12-24 High 1 / Medium 14): exported
 * activities receive intents from ANY app, so intake is an
 * allowlist, never a pass-through:
 *  - `getrixquick:` (the core-executed quick-start request) is
 *    never accepted from an intent; it only travels via private
 *    prefs written by QuickShareActivity after the user taps Start.
 *  - `file://` is rejected outright (confused-deputy read of
 *    app-private files, e.g. login cookies, as a "torrent").
 *  - content:// URIs from our own FileProvider are rejected for
 *    the same reason; other providers require a URI grant from
 *    the sender, which is the legitimate share path.
 *  - Copied torrents are size-capped, must look like bencode,
 *    and the incoming cache is pruned (count + age).
 */
object ShareIntake {
    private val linkRegex = Regex("""https?://\S+|magnet:\?\S+|getrix://\S+""")
    private const val MAX_TORRENT_BYTES = 1024 * 1024
    private const val MAX_LINK_CHARS = 4096
    private const val MAX_TEXT_SCAN = 8192
    private const val MAX_STREAM_URIS = 20
    private const val MAX_CACHED_TORRENTS = 20
    private const val CACHE_MAX_AGE_MS = 24L * 60 * 60 * 1000

    fun extract(context: Context, intent: Intent?): String? {
        if (intent == null) return null
        return when (intent.action) {
            Intent.ACTION_SEND -> {
                streamUri(intent)?.let { uri ->
                    if (isTorrent(intent, uri)) return copyTorrent(context, uri)
                }
                if (intent.type?.startsWith("text/") != true) return null
                val text = intent.getStringExtra(Intent.EXTRA_TEXT) ?: return null
                linkRegex.find(text.take(MAX_TEXT_SCAN))?.value
                    ?.trimEnd('.', ',', ')', ']')
                    ?.takeIf { it.length <= MAX_LINK_CHARS }
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                val uris: ArrayList<Uri>? = if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
                }
                uris?.take(MAX_STREAM_URIS)
                    ?.firstOrNull { isTorrent(intent, it) }
                    ?.let { copyTorrent(context, it) }
            }
            Intent.ACTION_VIEW, Intent.ACTION_SENDTO -> {
                val uri = intent.data ?: return null
                when (uri.scheme?.lowercase()) {
                    // Remote .torrent URL: hand the URL on, do not fetch.
                    "http", "https", "magnet", "getrix" ->
                        intent.dataString?.takeIf { it.length <= MAX_LINK_CHARS }
                    "content" ->
                        if (isTorrent(intent, uri)) copyTorrent(context, uri) else null
                    // file://, getrixquick:, javascript:, intent:, ...
                    else -> null
                }
            }
            else -> null
        }
    }

    private fun streamUri(intent: Intent): Uri? =
        if (Build.VERSION.SDK_INT >= 33) {
            intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(Intent.EXTRA_STREAM)
        }

    fun isTorrent(intent: Intent?, uri: Uri?): Boolean {
        if (uri == null) return false
        if (intent?.type == "application/x-bittorrent") return true
        val s = uri.toString().lowercase()
        return s.endsWith(".torrent") || s.contains(".torrent?")
    }

    /** True for a path this intake itself produced (cacheDir/incoming). */
    fun isIncomingTorrentPath(context: Context, path: String): Boolean {
        val dir = File(context.cacheDir, "incoming")
        return runCatching {
            val canonicalDir = dir.canonicalPath
            val canonical = File(path).canonicalPath
            canonical.startsWith(canonicalDir + File.separator) &&
                canonical.endsWith(".torrent", ignoreCase = true)
        }.getOrDefault(false)
    }

    /** Copy a .torrent content URI to cache; returns its path or null. */
    fun copyTorrent(context: Context, uri: Uri): String? {
        // Only content:// with a sender grant. file:// and our own
        // FileProvider would let any app make Getrix read its own
        // private files (login cookies, state) as a "torrent".
        if (uri.scheme?.lowercase() != "content") return null
        val authority = uri.authority?.lowercase() ?: return null
        if (authority == "${context.packageName}.fileprovider") return null
        val name = displayName(context, uri)
            ?.replace(Regex("[^A-Za-z0-9._-]"), "_")
            ?.take(120)
            ?.takeIf { it.isNotEmpty() && it != "." && it != ".." }
            ?: "shared.torrent"
        val safeName = if (name.endsWith(".torrent", ignoreCase = true)) name else "$name.torrent"
        val dir = File(context.cacheDir, "incoming").apply { mkdirs() }
        pruneCache(dir)
        var dest = File(dir, safeName)
        var n = 1
        while (dest.exists()) {
            dest = File(dir, safeName.removeSuffix(".torrent") + "-${n++}.torrent")
        }
        if (!isIncomingTorrentPath(context, dest.absolutePath)) return null
        return try {
            val input = context.contentResolver.openInputStream(uri) ?: return null
            input.use { stream ->
                dest.outputStream().use { out ->
                    val buf = ByteArray(64 * 1024)
                    var total = 0
                    while (true) {
                        val read = stream.read(buf)
                        if (read < 0) break
                        total += read
                        if (total > MAX_TORRENT_BYTES) {
                            dest.delete()
                            return null
                        }
                        out.write(buf, 0, read)
                    }
                }
            }
            // A torrent is a bencoded dict: first byte 'd'. Anything
            // else (e.g. a cookies file renamed .torrent) is dropped
            // and never queued for the core.
            val looksLikeTorrent = dest.length() in 1..MAX_TORRENT_BYTES.toLong() &&
                dest.inputStream().use { it.read() == 'd'.code }
            if (looksLikeTorrent) dest.absolutePath else {
                dest.delete()
                null
            }
        } catch (t: Throwable) {
            runCatching { dest.delete() }
            null
        }
    }

    /** Bound the incoming cache: drop stale files, cap the count. */
    private fun pruneCache(dir: File) {
        runCatching {
            val now = System.currentTimeMillis()
            val files = dir.listFiles()?.filter { it.isFile } ?: return
            files.filter { now - it.lastModified() > CACHE_MAX_AGE_MS }
                .forEach { it.delete() }
            val remaining = dir.listFiles()?.filter { it.isFile }
                ?.sortedBy { it.lastModified() } ?: return
            if (remaining.size >= MAX_CACHED_TORRENTS) {
                remaining.take(remaining.size - MAX_CACHED_TORRENTS + 1)
                    .forEach { it.delete() }
            }
        }
    }

    private fun displayName(context: Context, uri: Uri): String? = try {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { cursor ->
                if (cursor.moveToFirst()) cursor.getString(0) else null
            }
    } catch (t: Throwable) {
        null
    }
}
