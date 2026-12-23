package com.getrix.orin

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.webkit.MimeTypeMap
import androidx.activity.result.ActivityResultLauncher
import java.io.File
import org.json.JSONObject

/**
 * Android storage model (P1):
 *
 * Downloads land in the app-private folder first (random-access safe for
 * torrent pieces / segmented writes, no permission needed). When a
 * download completes, Rust calls [PublishDownload.publishJson] which
 * copies the finished file to the user-visible destination:
 *
 *  1. The SAF folder the user picked in Settings, if any — the tree URI
 *     permission is persisted with takePersistableUriPermission, so it
 *     survives restarts/reboots until the user clears it or revokes it
 *     in system settings. Sub-folders (multi-file torrents) are
 *     recreated inside the picked tree.
 *  2. Otherwise MediaStore under `Download/Getrix` (API 29+, no
 *     permission). Video/audio go into the Video/Audio collections with
 *     RELATIVE_PATH `Download/Getrix` so they also appear in gallery /
 *     music apps; everything else goes into the Downloads collection.
 *
 * If the picked folder is no longer writable (revoked, SD card removed)
 * publish falls back to MediaStore and says so in the result instead of
 * silently dropping the copy. On API < 29 without a picked folder there
 * is no permission-free public destination, so publish reports failure
 * and the file stays in the app folder (Settings steers the user to
 * pick a folder there).
 *
 * JNI surface (crates/dm-media/src/android.rs), all @JvmStatic:
 *   StorageFolder.statusJson(Context) -> String
 *   StorageFolder.pickFolder(Context) -> Boolean (launches the picker)
 *   StorageFolder.clearFolder(Context) -> String (status JSON)
 *   PublishDownload.publishJson(Context, path, relativeDir) -> String
 */
object StorageFolder {
    private const val PREFS = "getrix_storage"
    private const val KEY_TREE_URI = "tree_uri"
    private const val KEY_TREE_NAME = "tree_name"
    private const val KEY_LAST_ERROR = "last_error"

    /** Registered by MainActivity; null while no activity is alive. */
    @Volatile
    private var picker: ActivityResultLauncher<Uri?>? = null

    fun attachPicker(launcher: ActivityResultLauncher<Uri?>) {
        picker = launcher
    }

    fun detachPicker(launcher: ActivityResultLauncher<Uri?>) {
        if (picker === launcher) picker = null
    }

    private fun prefs(context: Context) =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    fun treeUri(context: Context): Uri? =
        prefs(context).getString(KEY_TREE_URI, null)?.takeIf { it.isNotEmpty() }
            ?.let { runCatching { Uri.parse(it) }.getOrNull() }

    /** True only while the persisted grant still includes write access. */
    fun isWritable(context: Context, uri: Uri): Boolean =
        context.contentResolver.persistedUriPermissions.any {
            it.uri == uri && it.isWritePermission
        }

    /**
     * Launch ACTION_OPEN_DOCUMENT_TREE via the activity-result launcher
     * MainActivity registered. Returns false when no activity is alive
     * (picker unavailable); the result arrives in [onPicked].
     */
    @JvmStatic
    fun pickFolder(context: Context): Boolean {
        val launcher = picker ?: return false
        val launch = Runnable {
            runCatching { launcher.launch(treeUri(context)) }
                .onFailure { setLastError(context, "Folder picker could not be opened: ${it.message}") }
        }
        if (Looper.myLooper() == Looper.getMainLooper()) launch.run()
        else Handler(Looper.getMainLooper()).post(launch)
        return true
    }

    /** Activity-result callback from MainActivity's OpenDocumentTree. */
    fun onPicked(context: Context, uri: Uri?) {
        if (uri == null) return // user cancelled; keep the old folder
        val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or
            Intent.FLAG_GRANT_WRITE_URI_PERMISSION
        val taken = runCatching {
            context.contentResolver.takePersistableUriPermission(uri, flags)
        }.isSuccess
        if (!taken || !isWritable(context, uri)) {
            // Read-only grant (some providers): unusable as a download
            // destination, so don't store it and tell the user why.
            runCatching { context.contentResolver.releasePersistableUriPermission(uri, flags) }
            setLastError(
                context,
                "That folder was granted read-only, so Getrix can't save downloads there. Pick a different folder.",
            )
            return
        }
        val previous = treeUri(context)
        if (previous != null && previous != uri) {
            runCatching {
                context.contentResolver.releasePersistableUriPermission(previous, flags)
            }
        }
        prefs(context).edit()
            .putString(KEY_TREE_URI, uri.toString())
            .putString(KEY_TREE_NAME, displayName(context, uri))
            .remove(KEY_LAST_ERROR)
            .apply()
    }

    /** Forget the picked folder and release its persisted permission. */
    @JvmStatic
    fun clearFolder(context: Context): String {
        val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or
            Intent.FLAG_GRANT_WRITE_URI_PERMISSION
        treeUri(context)?.let { uri ->
            runCatching {
                context.contentResolver.releasePersistableUriPermission(uri, flags)
            }
        }
        prefs(context).edit()
            .remove(KEY_TREE_URI)
            .remove(KEY_TREE_NAME)
            .remove(KEY_LAST_ERROR)
            .apply()
        return statusJson(context)
    }

    fun setLastError(context: Context, message: String?) {
        prefs(context).edit().apply {
            if (message.isNullOrEmpty()) remove(KEY_LAST_ERROR)
            else putString(KEY_LAST_ERROR, message)
        }.apply()
    }

    /**
     * {"available","mode":"saf"|"mediastore","name","uri","writable",
     *  "defaultLabel":"Downloads/Getrix","lastError"}
     */
    @JvmStatic
    fun statusJson(context: Context): String {
        val uri = treeUri(context)
        val writable = uri != null && isWritable(context, uri)
        return JSONObject()
            .put("available", true)
            .put("mode", if (uri != null) "saf" else "mediastore")
            .put("name", if (uri != null) {
                prefs(context).getString(KEY_TREE_NAME, null)
                    ?.takeIf { it.isNotEmpty() } ?: displayName(context, uri)
            } else {
                JSONObject.NULL
            })
            .put("uri", uri?.toString() ?: JSONObject.NULL)
            .put("writable", writable)
            .put("defaultLabel", "Downloads/Getrix")
            .put("lastError", prefs(context).getString(KEY_LAST_ERROR, null) ?: JSONObject.NULL)
            .toString()
    }

    /** Human folder name: provider DISPLAY_NAME, else decoded tree id. */
    fun displayName(context: Context, treeUri: Uri): String {
        val queried = runCatching {
            val docUri = DocumentsContract.buildDocumentUriUsingTree(
                treeUri,
                DocumentsContract.getTreeDocumentId(treeUri),
            )
            context.contentResolver.query(
                docUri,
                arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME),
                null, null, null,
            )?.use { cursor ->
                if (cursor.moveToFirst()) cursor.getString(0) else null
            }
        }.getOrNull()
        if (!queried.isNullOrBlank()) return queried
        return StorageNames.nameFromTreeId(
            runCatching { DocumentsContract.getTreeDocumentId(treeUri) }.getOrNull(),
        )
    }
}

/** Pure helpers, unit-tested without Android (StorageNamesTest). */
object StorageNames {
    /** Which MediaStore collection a MIME type belongs in. */
    fun collectionKind(mime: String): String = when {
        mime.startsWith("video/") -> "video"
        mime.startsWith("audio/") -> "audio"
        else -> "downloads"
    }

    /** "movie.mkv" + taken -> "movie (1).mkv"; no extension handled. */
    fun uniqueName(name: String, existing: Set<String>): String {
        if (name !in existing) return name
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        var n = 1
        while ("$stem ($n)$ext" in existing) n++
        return "$stem ($n)$ext"
    }

    /**
     * Sanitise a relative sub-folder ("Album/Disc 1") for a MediaStore
     * RELATIVE_PATH or SAF tree walk: no "..", no leading slash, no
     * control characters. Returns "" for the destination root.
     */
    fun safeRelativeDir(relativeDir: String): String =
        relativeDir.split('/', '\\')
            .map { segment ->
                segment.trim().replace(Regex("[\\u0000-\\u001f]"), "_")
            }
            .filter { it.isNotEmpty() && it != "." && it != ".." }
            .joinToString("/")

    /** "primary:Download/Getrix" -> "Getrix"; "primary:" -> "Internal storage". */
    fun nameFromTreeId(treeId: String?): String {
        val path = treeId?.substringAfter(':', "")?.trim('/') ?: ""
        if (path.isEmpty()) {
            return if (treeId?.startsWith("primary:") == true) "Internal storage" else "Selected folder"
        }
        return path.substringAfterLast('/')
    }
}

object PublishDownload {
    fun workingDir(context: Context): File =
        File(context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS), "incoming")
            .apply { mkdirs() }

    fun mimeOf(file: File): String {
        val ext = file.extension.lowercase()
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
            ?: when (ext) {
                // MimeTypeMap misses some containers on older Android.
                "mkv" -> "video/x-matroska"
                "opus" -> "audio/opus"
                "flac" -> "audio/flac"
                "m4b" -> "audio/mp4"
                "webp" -> "image/webp"
                else -> "application/octet-stream"
            }
    }

    /**
     * Copy [path] to the picked SAF folder (recreating [relativeDir]
     * inside it) or to MediaStore `Download/Getrix[/relativeDir]`.
     * Serialized: completions can burst, and name-uniqueness checks
     * must not race. Returns JSON:
     * {"ok","uri","destination","fallback","error"}
     */
    @JvmStatic
    @Synchronized
    fun publishJson(context: Context, path: String, relativeDir: String): String {
        val file = File(path)
        if (!file.isFile) {
            return result(false, null, null, false, "Finished file is missing: ${file.name}")
        }
        val relDir = StorageNames.safeRelativeDir(relativeDir)
        val tree = StorageFolder.treeUri(context)
        var safError: String? = null
        if (tree != null) {
            if (StorageFolder.isWritable(context, tree)) {
                try {
                    val uri = publishToTree(context, tree, file, relDir)
                    StorageFolder.setLastError(context, null)
                    val folderName = StorageFolder.displayName(context, tree)
                    val dest = if (relDir.isEmpty()) folderName else "$folderName/$relDir"
                    return result(true, uri.toString(), dest, false, null)
                } catch (t: Throwable) {
                    safError = "Picked folder failed (${t.message ?: t.javaClass.simpleName})"
                }
            } else {
                safError = "Picked folder is no longer writable (permission revoked or storage removed)"
            }
        }
        // MediaStore default / fallback.
        if (Build.VERSION.SDK_INT < 29) {
            val error = safError?.let { "$it; " } ?: ""
            return result(
                false, null, null, false,
                error + "this Android version needs a picked folder in Settings > Storage " +
                    "to save outside the app folder",
            )
        }
        return try {
            val uri = publishToMediaStore(context, file, relDir)
            if (safError != null) {
                StorageFolder.setLastError(
                    context,
                    "$safError — saved to Downloads/Getrix instead.",
                )
            }
            val dest = if (relDir.isEmpty()) "Downloads/Getrix" else "Downloads/Getrix/$relDir"
            result(true, uri.toString(), dest, safError != null, safError)
        } catch (t: Throwable) {
            result(
                false, null, null, safError != null,
                listOfNotNull(safError, "MediaStore publish failed: ${t.message}")
                    .joinToString("; "),
            )
        }
    }

    private fun result(
        ok: Boolean,
        uri: String?,
        destination: String?,
        fallback: Boolean,
        error: String?,
    ): String = JSONObject()
        .put("ok", ok)
        .put("uri", uri ?: JSONObject.NULL)
        .put("destination", destination ?: JSONObject.NULL)
        .put("fallback", fallback)
        .put("error", error ?: JSONObject.NULL)
        .toString()

    // ---- SAF tree ----

    private fun publishToTree(
        context: Context,
        treeUri: Uri,
        file: File,
        relDir: String,
    ): Uri {
        val resolver = context.contentResolver
        var parentDocId = DocumentsContract.getTreeDocumentId(treeUri)
        for (segment in relDir.split('/').filter { it.isNotEmpty() }) {
            parentDocId = ensureChildDir(context, treeUri, parentDocId, segment)
        }
        val parentUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, parentDocId)
        val name = StorageNames.uniqueName(file.name, childNames(context, treeUri, parentDocId))
        val mime = mimeOf(file)
        val docUri = DocumentsContract.createDocument(resolver, parentUri, mime, name)
            ?: throw IllegalStateException("provider refused to create $name")
        try {
            val out = resolver.openOutputStream(docUri, "w")
                ?: throw IllegalStateException("provider refused to open $name for writing")
            out.use { stream ->
                file.inputStream().use { it.copyTo(stream, bufferSize = 256 * 1024) }
            }
        } catch (t: Throwable) {
            runCatching { DocumentsContract.deleteDocument(resolver, docUri) }
            throw t
        }
        return docUri
    }

    /** Find or create a child directory; returns its document id. */
    private fun ensureChildDir(
        context: Context,
        treeUri: Uri,
        parentDocId: String,
        name: String,
    ): String {
        val resolver = context.contentResolver
        val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocId)
        resolver.query(
            childrenUri,
            arrayOf(
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                DocumentsContract.Document.COLUMN_MIME_TYPE,
            ),
            null, null, null,
        )?.use { cursor ->
            while (cursor.moveToNext()) {
                if (cursor.getString(1) == name &&
                    cursor.getString(2) == DocumentsContract.Document.MIME_TYPE_DIR
                ) {
                    return cursor.getString(0)
                }
            }
        }
        val parentUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, parentDocId)
        val created = DocumentsContract.createDocument(
            resolver, parentUri, DocumentsContract.Document.MIME_TYPE_DIR, name,
        ) ?: throw IllegalStateException("provider refused to create folder $name")
        return DocumentsContract.getDocumentId(created)
    }

    private fun childNames(context: Context, treeUri: Uri, parentDocId: String): Set<String> {
        val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocId)
        val names = mutableSetOf<String>()
        context.contentResolver.query(
            childrenUri,
            arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME),
            null, null, null,
        )?.use { cursor ->
            while (cursor.moveToNext()) {
                cursor.getString(0)?.let { names.add(it) }
            }
        }
        return names
    }

    // ---- MediaStore (API 29+) ----

    private fun publishToMediaStore(context: Context, file: File, relDir: String): Uri {
        val mime = mimeOf(file)
        val collection = when (StorageNames.collectionKind(mime)) {
            // Video/Audio collections + Download/Getrix path: visible in
            // gallery/music apps AND in the Downloads folder.
            "video" -> MediaStore.Video.Media.EXTERNAL_CONTENT_URI
            "audio" -> MediaStore.Audio.Media.EXTERNAL_CONTENT_URI
            else -> MediaStore.Downloads.EXTERNAL_CONTENT_URI
        }
        val relativePath = Environment.DIRECTORY_DOWNLOADS + "/Getrix" +
            if (relDir.isEmpty()) "" else "/$relDir"
        // Dedupe (1.0.4): same title again -> "Title - TikTok (1).mp4"
        // instead of MediaStore silently renaming or overwriting.
        val existing = mutableSetOf<String>()
        runCatching {
            context.contentResolver.query(
                collection,
                arrayOf(MediaStore.MediaColumns.DISPLAY_NAME),
                "${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ?",
                arrayOf("$relativePath%"), null,
            )?.use { c ->
                while (c.moveToNext()) c.getString(0)?.let { existing.add(it) }
            }
        }
        val displayName = StorageNames.uniqueName(file.name, existing)
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, displayName)
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, relativePath)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val resolver = context.contentResolver
        val uri = resolver.insert(collection, values)
            ?: throw IllegalStateException("MediaStore refused ${file.name}")
        try {
            val out = resolver.openOutputStream(uri)
                ?: throw IllegalStateException("MediaStore refused to open ${file.name}")
            out.use { stream ->
                file.inputStream().use { it.copyTo(stream, bufferSize = 256 * 1024) }
            }
        } catch (t: Throwable) {
            resolver.delete(uri, null, null) // don't leave a pending ghost entry
            throw t
        }
        values.clear()
        values.put(MediaStore.MediaColumns.IS_PENDING, 0)
        resolver.update(uri, values, null, null)
        return uri
    }
}
