package com.getrix.app

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import java.io.File

/**
 * Storage model: download into app-specific external dir (no permission,
 * random-access safe for torrent pieces), publish finished files to
 * MediaStore.Downloads/Getrix (API 29+, no permission). Pre-29 keeps the
 * file in the app dir and returns null (caller surfaces the path).
 * SAF user-picked tree is a later option for custom folders.
 */
object PublishDownload {
    fun workingDir(context: Context): File =
        File(context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS), "incoming")
            .apply { mkdirs() }

    fun toDownloads(context: Context, file: File, mime: String): Uri? {
        if (Build.VERSION.SDK_INT < 29) return null
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, file.name)
            put(MediaStore.Downloads.MIME_TYPE, mime)
            put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/Getrix")
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val resolver = context.contentResolver
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return null
        try {
            resolver.openOutputStream(uri)?.use { out ->
                file.inputStream().use { it.copyTo(out, bufferSize = 256 * 1024) }
            } ?: return null
        } catch (t: Throwable) {
            resolver.delete(uri, null, null) // don't leave a pending ghost entry
            throw t
        }
        values.clear()
        values.put(MediaStore.Downloads.IS_PENDING, 0)
        resolver.update(uri, values, null, null)
        return uri
    }
}
