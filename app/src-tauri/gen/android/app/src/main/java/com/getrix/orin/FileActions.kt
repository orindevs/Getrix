package com.getrix.orin

import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.os.Build
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.util.Base64
import android.util.Size
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import java.io.ByteArrayOutputStream
import java.io.File
import org.json.JSONObject

/**
 * Finished-file actions (1.0.4): Share (FileProvider / published
 * content://), Rename + Delete of the *published* copy (MediaStore
 * Downloads/Getrix or the picked SAF folder), Open Downloads folder,
 * and a real thumbnail (video frame / image) as a data URI for the
 * UI when no remote thumbnail exists. JNI surface is via
 * AndroidSystem @JvmStatic wrappers; all results are simple JSON.
 */
object FileActions {

    fun mimeOf(name: String): String =
        MimeTypeMap.getSingleton()
            .getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase())
            ?: when (name.substringAfterLast('.', "").lowercase()) {
                "mkv" -> "video/x-matroska"
                "opus" -> "audio/opus"
                "flac" -> "audio/flac"
                "webp" -> "image/webp"
                else -> "application/octet-stream"
            }

    /**
     * Published copy URI. The published copy may be deduped
     * ("Title - TikTok (1).mp4") while the internal file keeps the
     * plain name, so match exact name or a " (n)" variant, preferring
     * the one whose size equals the internal file's size.
     */
    fun publishedUri(context: Context, name: String, size: Long = 0L): Uri? {
        mediaStoreUri(context, name, size)?.let { return it }
        return safChildUri(context, name, size)
    }

    private fun nameVariants(name: String): Regex {
        val stem = name.substringBeforeLast('.', name)
        val ext = name.substringAfterLast('.', "")
        val stemQ = Regex.escape(stem)
        return if (ext.isEmpty() || ext == name) {
            Regex("^$stemQ( \\(\\d+\\))?$")
        } else {
            Regex("^$stemQ( \\(\\d+\\))?\\.${Regex.escape(ext)}$")
        }
    }

    private fun mediaStoreCollections(): List<Uri> = listOf(
        MediaStore.Downloads.EXTERNAL_CONTENT_URI,
        MediaStore.Video.Media.EXTERNAL_CONTENT_URI,
        MediaStore.Audio.Media.EXTERNAL_CONTENT_URI,
    )

    private fun mediaStoreUri(context: Context, name: String, size: Long): Uri? {
        if (Build.VERSION.SDK_INT < 29) return null
        val stem = name.substringBeforeLast('.', name)
        val likeStem = stem.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")
        val variants = nameVariants(name)
        var exact: Uri? = null
        var variant: Uri? = null
        for (collection in mediaStoreCollections()) {
            runCatching {
                context.contentResolver.query(
                    collection,
                    arrayOf(
                        MediaStore.MediaColumns._ID,
                        MediaStore.MediaColumns.DISPLAY_NAME,
                        MediaStore.MediaColumns.SIZE,
                    ),
                    "${MediaStore.MediaColumns.DISPLAY_NAME} LIKE ? ESCAPE '\\' AND " +
                        "${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ?",
                    arrayOf("$likeStem%", "Download/Getrix%"), null,
                )?.use { c ->
                    while (c.moveToNext()) {
                        val display = c.getString(1) ?: continue
                        if (!variants.matches(display)) continue
                        val uri = ContentUris.withAppendedId(collection, c.getLong(0))
                        val rowSize = if (c.isNull(2)) 0L else c.getLong(2)
                        val sizeMatch = size > 0 && rowSize == size
                        if (display == name && sizeMatch) return uri
                        if (display != name && sizeMatch && variant == null) variant = uri
                        if (display == name && exact == null) exact = uri
                    }
                }
            }
        }
        // A size-matched deduped copy beats a same-name different file.
        return variant ?: exact
    }

    private fun safChildUri(context: Context, name: String, size: Long): Uri? {
        val tree = StorageFolder.treeUri(context) ?: return null
        val variants = nameVariants(name)
        var exact: Uri? = null
        var variant: Uri? = null
        runCatching {
            val parentDocId = DocumentsContract.getTreeDocumentId(tree)
            val childrenUri =
                DocumentsContract.buildChildDocumentsUriUsingTree(tree, parentDocId)
            context.contentResolver.query(
                childrenUri,
                arrayOf(
                    DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                    DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                    DocumentsContract.Document.COLUMN_SIZE,
                ),
                null, null, null,
            )?.use { cursor ->
                while (cursor.moveToNext()) {
                    val display = cursor.getString(1) ?: continue
                    if (!variants.matches(display)) continue
                    val uri = DocumentsContract.buildDocumentUriUsingTree(
                        tree, cursor.getString(0),
                    )
                    val rowSize = if (cursor.isNull(2)) 0L else cursor.getLong(2)
                    val sizeMatch = size > 0 && rowSize == size
                    if (display == name && sizeMatch) return uri
                    if (display != name && sizeMatch && variant == null) variant = uri
                    if (display == name && exact == null) exact = uri
                }
            }
        }
        return variant ?: exact
    }

    /** Share sheet for a finished file. False when missing/no app. */
    fun share(context: Context, path: String): Boolean {
        val file = File(path)
        val uri: Uri = when {
            path.startsWith("content://") -> Uri.parse(path)
            file.isFile -> runCatching {
                FileProvider.getUriForFile(
                    context, "${context.packageName}.fileprovider", file,
                )
            }.getOrNull() ?: publishedUri(context, file.name) ?: return false
            else -> publishedUri(context, file.name) ?: return false
        }
        val name = if (file.name.isNotEmpty()) file.name else "download"
        val send = Intent(Intent.ACTION_SEND).apply {
            type = mimeOf(name)
            putExtra(Intent.EXTRA_STREAM, uri)
            putExtra(Intent.EXTRA_SUBJECT, name)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        val chooser = Intent.createChooser(send, "Share file").apply {
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        return runCatching { context.startActivity(chooser); true }.getOrDefault(false)
    }

    /** Open the system Downloads folder (where Downloads/Getrix lives). */
    fun openDownloads(context: Context): Boolean {
        val candidates = listOf(
            Intent("android.intent.action.VIEW_DOWNLOADS"),
            Intent(Intent.ACTION_VIEW).setDataAndType(
                Uri.parse("content://com.android.externalstorage.documents/document/primary%3ADownload%2FGetrix"),
                DocumentsContract.Document.MIME_TYPE_DIR,
            ),
            Intent(Intent.ACTION_OPEN_DOCUMENT_TREE),
        )
        for (intent in candidates) {
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            if (runCatching { context.startActivity(intent); true }.getOrDefault(false)) {
                return true
            }
        }
        return false
    }

    /**
     * Rename the published copy oldName -> newName (MediaStore update
     * or SAF renameDocument). {"ok":bool,"found":bool,"error":...}
     * found=false means no published copy (internal-only file).
     */
    fun renamePublishedJson(
        context: Context, oldName: String, newName: String, size: Long = 0L,
    ): String {
        val uri = publishedUri(context, oldName, size)
            ?: return JSONObject().put("ok", true).put("found", false).toString()
        val ok = runCatching {
            if (DocumentsContract.isDocumentUri(context, uri)) {
                DocumentsContract.renameDocument(context.contentResolver, uri, newName) != null
            } else {
                val values = ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, newName)
                }
                context.contentResolver.update(uri, values, null, null) > 0
            }
        }.getOrDefault(false)
        return JSONObject()
            .put("ok", ok).put("found", true)
            .put("error", if (ok) JSONObject.NULL else "Couldn't rename the copy in Downloads/Getrix")
            .toString()
    }

    /** Delete the published copy. Same JSON shape as rename. */
    fun deletePublishedJson(context: Context, name: String, size: Long = 0L): String {
        val uri = publishedUri(context, name, size)
            ?: return JSONObject().put("ok", true).put("found", false).toString()
        val ok = runCatching {
            if (DocumentsContract.isDocumentUri(context, uri)) {
                DocumentsContract.deleteDocument(context.contentResolver, uri)
            } else {
                context.contentResolver.delete(uri, null, null) > 0
            }
        }.getOrDefault(false)
        return JSONObject()
            .put("ok", ok).put("found", true)
            .put("error", if (ok) JSONObject.NULL else "Couldn't delete the copy in Downloads/Getrix")
            .toString()
    }

    /**
     * Real thumbnail for a finished file as a JPEG data URI (video
     * frame via MediaMetadataRetriever, image decode, audio cover
     * art), or "" when none can be made. Bounded to ~360px.
     */
    fun thumbnailDataUri(context: Context, path: String): String {
        val bmp = thumbnailBitmap(context, path) ?: return ""
        return runCatching {
            val scaled = scaleDown(bmp, 360)
            val out = ByteArrayOutputStream()
            scaled.compress(Bitmap.CompressFormat.JPEG, 78, out)
            "data:image/jpeg;base64," +
                Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP)
        }.getOrDefault("")
    }

    fun thumbnailBitmap(context: Context, path: String): Bitmap? {
        val file = File(path)
        // Published copy: system thumbnail (API 29+).
        if (!file.isFile && Build.VERSION.SDK_INT >= 29) {
            publishedUri(context, file.name)?.let { uri ->
                runCatching {
                    context.contentResolver.loadThumbnail(uri, Size(360, 360), null)
                }.getOrNull()?.let { return it }
            }
            return null
        }
        if (!file.isFile) return null
        val ext = file.extension.lowercase()
        if (ext in setOf("jpg", "jpeg", "png", "gif", "webp", "bmp", "avif")) {
            return runCatching {
                val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeFile(path, bounds)
                var sample = 1
                while (bounds.outWidth / sample > 720 || bounds.outHeight / sample > 720) {
                    sample *= 2
                }
                BitmapFactory.decodeFile(
                    path, BitmapFactory.Options().apply { inSampleSize = sample },
                )
            }.getOrNull()
        }
        // Video frame / audio cover art.
        return runCatching {
            val retriever = MediaMetadataRetriever()
            try {
                retriever.setDataSource(path)
                val durationMs = retriever
                    .extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)
                    ?.toLongOrNull() ?: 0L
                val atUs = if (durationMs > 2000) 1_000_000L else 0L
                retriever.getFrameAtTime(atUs, MediaMetadataRetriever.OPTION_CLOSEST_SYNC)
                    ?: retriever.embeddedPicture?.let {
                        BitmapFactory.decodeByteArray(it, 0, it.size)
                    }
            } finally {
                runCatching { retriever.release() }
            }
        }.getOrNull()
    }

    fun scaleDown(bmp: Bitmap, maxDim: Int): Bitmap {
        val largest = maxOf(bmp.width, bmp.height)
        if (largest <= maxDim || largest == 0) return bmp
        val ratio = maxDim.toFloat() / largest
        return Bitmap.createScaledBitmap(
            bmp,
            (bmp.width * ratio).toInt().coerceAtLeast(1),
            (bmp.height * ratio).toInt().coerceAtLeast(1),
            true,
        )
    }
}
