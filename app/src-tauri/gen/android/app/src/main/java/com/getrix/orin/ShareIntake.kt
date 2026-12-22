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
 *  - ACTION_VIEW magnet:/getrix:///.torrent (content/file)
 * .torrent content URIs are copied into cacheDir/incoming and the
 * absolute file path is queued for Rust (it cannot read content://).
 */
object ShareIntake {
    private val linkRegex = Regex("""https?://\S+|magnet:\?\S+|getrix://\S+""")
    private const val MAX_TORRENT_BYTES = 1024 * 1024

    fun extract(context: Context, intent: Intent?): String? {
        if (intent == null) return null
        return when (intent.action) {
            Intent.ACTION_SEND -> {
                streamUri(intent)?.let { uri ->
                    if (isTorrent(intent, uri)) return copyTorrent(context, uri)
                }
                if (intent.type?.startsWith("text/") != true) return null
                val text = intent.getStringExtra(Intent.EXTRA_TEXT) ?: return null
                linkRegex.find(text)?.value?.trimEnd('.', ',', ')', ']')
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                val uris: ArrayList<Uri>? = if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
                }
                uris?.firstOrNull { isTorrent(intent, it) }
                    ?.let { copyTorrent(context, it) }
            }
            Intent.ACTION_VIEW, Intent.ACTION_SENDTO -> {
                val uri = intent.data ?: return null
                if (isTorrent(intent, uri)) copyTorrent(context, uri)
                else intent.dataString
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

    /** Copy a .torrent content/file URI to cache; returns its path or null. */
    fun copyTorrent(context: Context, uri: Uri): String? {
        if (uri.scheme == "file") {
            val path = uri.path ?: return null
            return if (File(path).isFile) path else null
        }
        val name = displayName(context, uri)
            ?.replace(Regex("[^A-Za-z0-9._-]"), "_")
            ?.takeIf { it.isNotEmpty() }
            ?: "shared.torrent"
        val safeName = if (name.endsWith(".torrent", ignoreCase = true)) name else "$name.torrent"
        val dir = File(context.cacheDir, "incoming").apply { mkdirs() }
        var dest = File(dir, safeName)
        var n = 1
        while (dest.exists()) {
            dest = File(dir, safeName.removeSuffix(".torrent") + "-${n++}.torrent")
        }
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
                        if (total > MAX_TORRENT_BYTES) return null
                        out.write(buf, 0, read)
                    }
                }
            }
            if (dest.length() == 0L) null else dest.absolutePath
        } catch (t: Throwable) {
            null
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
