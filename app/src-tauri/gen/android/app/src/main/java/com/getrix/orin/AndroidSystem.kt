package com.getrix.orin

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.PowerManager
import android.provider.Settings
import android.webkit.MimeTypeMap
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.FileProvider
import java.io.File
import org.json.JSONObject

/**
 * JNI entry points called from Rust (crates/dm-media/src/android.rs):
 * updateDownloadService / stopDownloadService / notifyComplete /
 * notifyFailed / systemStatusJson / openBatterySettings.
 * All @JvmStatic so the Rust static-method signatures match.
 */
object AndroidSystem {
    private const val CHANNEL_DONE = "completed"
    private const val CHANNEL_FAILED = "failed"

    /**
     * Create every channel up front (called from MainActivity) so
     * they exist in system settings before the first download.
     * POST_NOTIFICATIONS itself is a runtime permission on
     * Android 13+: declaring it in the manifest is not enough —
     * MainActivity requests it, otherwise the FGS progress and
     * completion/failure notifications are silently suppressed
     * (the 1.0.4 "no download notification" root cause).
     */
    @JvmStatic
    fun ensureChannels(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        manager.createNotificationChannel(
            NotificationChannel(
                GetrixDownloadService.CHANNEL_ID, "Downloads",
                NotificationManager.IMPORTANCE_LOW,
            ).apply { description = "Active download progress" },
        )
        ensureChannel(context, CHANNEL_DONE, "Completed downloads")
        ensureChannel(context, CHANNEL_FAILED, "Failed downloads")
    }

    /**
     * Native clipboard read for the Add sheet Paste button.
     * navigator.clipboard.readText() is denied in the Android
     * WebView (no clipboard permission grant), so Paste silently
     * did nothing on the phone; ClipboardManager works because
     * Getrix is the foreground app when the user taps Paste.
     * Returns "" when the clipboard is empty or non-text.
     */
    @JvmStatic
    fun clipboardText(context: Context): String {
        val cm = context.getSystemService(ClipboardManager::class.java) ?: return ""
        return runCatching {
            val clip = cm.primaryClip ?: return ""
            if (clip.itemCount == 0) return ""
            clip.getItemAt(0).coerceToText(context)?.toString() ?: ""
        }.getOrDefault("")
    }

    /** Native clipboard write (copy link/path); false on failure. */
    @JvmStatic
    fun clipboardSetText(context: Context, text: String): Boolean {
        val cm = context.getSystemService(ClipboardManager::class.java) ?: return false
        return runCatching {
            val clip = ClipData.newPlainText("Getrix", text)
            // Mark sensitive (links may carry tokens): hides the
            // content from the clipboard preview on Android 13+.
            if (android.os.Build.VERSION.SDK_INT >= 33) {
                clip.description.extras = android.os.PersistableBundle().apply {
                    putBoolean(
                        android.content.ClipDescription.EXTRA_IS_SENSITIVE, true,
                    )
                }
            }
            cm.setPrimaryClip(clip)
            true
        }.getOrDefault(false)
    }

    /** System per-app notification settings (permission recovery). */
    @JvmStatic
    fun openNotificationSettings(context: Context) {
        val intent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
            .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val fallback = Intent(
            Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.parse("package:${context.packageName}"),
        ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        runCatching { context.startActivity(intent) }
            .recoverCatching { context.startActivity(fallback) }
    }

    @JvmStatic
    fun updateDownloadService(
        context: Context,
        title: String,
        percent: Int,
        paused: Boolean,
        detail: String,
    ) {
        YtDlpBridge.init(context)
        GetrixDownloadService.update(context, title, percent, paused, detail)
    }

    /** FGS update with the real thumbnail as notification large icon. */
    @JvmStatic
    fun updateDownloadServiceThumb(
        context: Context,
        title: String,
        percent: Int,
        paused: Boolean,
        detail: String,
        thumbnailUrl: String,
    ) {
        YtDlpBridge.init(context)
        GetrixDownloadService.update(context, title, percent, paused, detail, thumbnailUrl)
    }

    @JvmStatic
    fun shareFile(context: Context, path: String): Boolean =
        FileActions.share(context, path)

    @JvmStatic
    fun openDownloadsFolder(context: Context): Boolean =
        FileActions.openDownloads(context)

    @JvmStatic
    fun renamePublishedJson(
        context: Context, oldName: String, newName: String, size: String,
    ): String = FileActions.renamePublishedJson(
        context, oldName, newName, size.toLongOrNull() ?: 0L,
    )

    @JvmStatic
    fun deletePublishedJson(context: Context, name: String, size: String): String =
        FileActions.deletePublishedJson(context, name, size.toLongOrNull() ?: 0L)

    /** JPEG data URI thumbnail (video frame/image), "" when none. */
    @JvmStatic
    fun fileThumbnail(context: Context, path: String): String =
        FileActions.thumbnailDataUri(context, path)

    @JvmStatic
    fun stopDownloadService(context: Context) {
        GetrixDownloadService.stop(context)
    }

    /**
     * Completion notification; tap opens the downloaded file. [path] is
     * the published content:// URI (SAF/MediaStore) when publish
     * succeeded, else the app-private file path (FileProvider).
     */
    @JvmStatic
    fun notifyComplete(context: Context, title: String, path: String) {
        ensureChannel(context, CHANNEL_DONE, "Completed downloads")
        val published = path.takeIf { it.startsWith("content://") }
            ?.let { runCatching { Uri.parse(it) }.getOrNull() }
        val file = path.takeIf { it.isNotEmpty() && published == null }?.let { File(it) }
        val openIntent = when {
            published != null -> {
                val mime = runCatching { context.contentResolver.getType(published) }
                    .getOrNull() ?: "*/*"
                Intent(Intent.ACTION_VIEW)
                    .setDataAndType(published, mime)
                    .addFlags(
                        Intent.FLAG_GRANT_READ_URI_PERMISSION or
                            Intent.FLAG_ACTIVITY_NEW_TASK,
                    )
            }
            file != null && file.isFile -> {
                val uri = runCatching {
                    FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)
                }.getOrNull()
                if (uri != null) {
                    val ext = file.extension.lowercase()
                    val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "*/*"
                    Intent(Intent.ACTION_VIEW)
                        .setDataAndType(uri, mime)
                        .addFlags(
                            Intent.FLAG_GRANT_READ_URI_PERMISSION or
                                Intent.FLAG_ACTIVITY_NEW_TASK,
                        )
                } else {
                    openAppIntent(context)
                }
            }
            else -> openAppIntent(context)
        }
        val pending = PendingIntent.getActivity(
            context,
            title.hashCode(),
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = NotificationCompat.Builder(context, CHANNEL_DONE)
            .setSmallIcon(android.R.drawable.stat_sys_download_done)
            .setContentTitle(title.ifEmpty { "Download complete" })
            .setContentText("Download complete — tap to open")
            .setAutoCancel(true)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(
                NotificationCompat.Builder(context, CHANNEL_DONE)
                    .setSmallIcon(android.R.drawable.stat_sys_download_done)
                    .setContentTitle("Getrix")
                    .setContentText("Download complete")
                    .build(),
            )
            .setContentIntent(pending)
        // Real thumbnail as large icon when we can make one.
        runCatching {
            val bmp = when {
                file != null && file.isFile ->
                    FileActions.thumbnailBitmap(context, file.absolutePath)
                published != null && android.os.Build.VERSION.SDK_INT >= 29 ->
                    context.contentResolver.loadThumbnail(
                        published, android.util.Size(256, 256), null,
                    )
                else -> null
            }
            if (bmp != null) builder.setLargeIcon(FileActions.scaleDown(bmp, 256))
        }
        val notification = builder.build()
        // Full hash of title+path: the old 10-bit id made unrelated
        // completions overwrite each other in the shade.
        notify(context, notificationId("done:$title:$path"), notification)
    }

    /** Open a finished download in the system player/viewer.
     *  Works offline: published content:// or app-private file via
     *  FileProvider. False when missing or no app can open it. */
    @JvmStatic
    fun openFile(context: Context, path: String): Boolean {
        val published = path.takeIf { it.startsWith("content://") }
            ?.let { runCatching { Uri.parse(it) }.getOrNull() }
        val file = path.takeIf { it.isNotEmpty() && published == null }?.let { File(it) }
        val intent = when {
            published != null -> {
                val mime = runCatching { context.contentResolver.getType(published) }
                    .getOrNull() ?: "*/*"
                Intent(Intent.ACTION_VIEW).setDataAndType(published, mime)
            }
            file != null && file.isFile -> {
                val uri = runCatching {
                    FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)
                }.getOrNull() ?: mediaStoreUri(context, file.name) ?: return false
                val mime = MimeTypeMap.getSingleton()
                    .getMimeTypeFromExtension(file.extension.lowercase()) ?: "*/*"
                Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime)
            }
            else -> return false
        }
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        return runCatching { context.startActivity(intent); true }.getOrDefault(false)
    }

    /** Published copy in MediaStore Downloads/Getrix, by file name. */
    private fun mediaStoreUri(context: Context, name: String): Uri? {
        if (android.os.Build.VERSION.SDK_INT < 29) return null
        return runCatching {
            context.contentResolver.query(
                android.provider.MediaStore.Downloads.EXTERNAL_CONTENT_URI,
                arrayOf(android.provider.MediaStore.Downloads._ID),
                "${android.provider.MediaStore.Downloads.DISPLAY_NAME} = ?",
                arrayOf(name), null,
            )?.use { c ->
                if (c.moveToFirst()) android.content.ContentUris.withAppendedId(
                    android.provider.MediaStore.Downloads.EXTERNAL_CONTENT_URI, c.getLong(0))
                else null
            }
        }.getOrNull()
    }

    /** Failure notification with a Retry action queued to Rust. */
    @JvmStatic
    fun notifyFailed(context: Context, title: String, downloadId: String) {
        ensureChannel(context, CHANNEL_FAILED, "Failed downloads")
        val openApp = PendingIntent.getActivity(
            context,
            1,
            openAppIntent(context),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = NotificationCompat.Builder(context, CHANNEL_FAILED)
            .setSmallIcon(android.R.drawable.stat_notify_error)
            .setContentTitle(title.ifEmpty { "Download failed" })
            .setAutoCancel(true)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(
                NotificationCompat.Builder(context, CHANNEL_FAILED)
                    .setSmallIcon(android.R.drawable.stat_notify_error)
                    .setContentTitle("Getrix")
                    .setContentText("Download failed")
                    .build(),
            )
            .setContentIntent(openApp)
        if (downloadId.isNotEmpty()) {
            // Retry only for a real download id. An empty id means
            // "all" on the Rust side, so a Retry button on a
            // quick-download start failure would resume everything.
            val retryIntent = Intent(context, DownloadActionReceiver::class.java)
                .setAction(GetrixDownloadService.ACTION_RETRY)
                .putExtra(GetrixDownloadService.EXTRA_ID, downloadId)
            val retry = PendingIntent.getBroadcast(
                context,
                notificationId("retry:$downloadId"),
                retryIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            builder.setContentText("Download failed").addAction(0, "Retry", retry)
        } else {
            builder.setContentText("Tap to open Getrix and try again")
        }
        notify(context, notificationId("failed:$title:$downloadId"), builder.build())
    }

    /** Stable non-zero notification id from a key string. */
    private fun notificationId(key: String): Int =
        key.hashCode().let { if (it == 0 || it == GetrixDownloadService.NOTIF_ID) 2001 else it }

    /** {"metered","wifi","connected","batteryOptimized","notifications"} */
    @JvmStatic
    fun systemStatusJson(context: Context): String {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        val caps = cm?.activeNetwork?.let { cm.getNetworkCapabilities(it) }
        val connected = caps?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) == true
        val wifi = caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        val metered = connected &&
            (caps?.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) != true ||
                cm.isActiveNetworkMetered)
        val pm = context.getSystemService(PowerManager::class.java)
        val batteryOptimized =
            pm?.isIgnoringBatteryOptimizations(context.packageName) != true
        val notifications = NotificationManagerCompat.from(context).areNotificationsEnabled()
        return JSONObject()
            .put("metered", metered)
            .put("wifi", wifi)
            .put("connected", connected)
            .put("batteryOptimized", batteryOptimized)
            .put("notifications", notifications)
            .toString()
    }

    @JvmStatic
    fun openBatterySettings(context: Context) {
        val direct = Intent(
            Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
            Uri.parse("package:${context.packageName}"),
        ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val fallback = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        runCatching { context.startActivity(direct) }
            .recoverCatching { context.startActivity(fallback) }
    }

    private fun openAppIntent(context: Context): Intent =
        Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)

    private fun ensureChannel(context: Context, id: String, name: String) {
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        manager.createNotificationChannel(
            NotificationChannel(id, name, NotificationManager.IMPORTANCE_DEFAULT),
        )
    }

    private fun notify(context: Context, id: Int, notification: android.app.Notification) {
        // POST_NOTIFICATIONS may be denied; never crash the Rust
        // caller, but log it — silent suppression hid the missing
        // runtime-permission request for a whole release.
        val manager = NotificationManagerCompat.from(context)
        if (!manager.areNotificationsEnabled()) {
            android.util.Log.w(
                "GetrixNotify",
                "notifications disabled (POST_NOTIFICATIONS not granted); dropping id=$id",
            )
            return
        }
        runCatching { manager.notify(id, notification) }
            .onFailure { android.util.Log.w("GetrixNotify", "notify failed id=$id", it) }
    }
}

/** Notification actions (retry) that must work while the FGS is stopped. */
class DownloadActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent?) {
        val action = intent?.action
            ?.removePrefix("com.getrix.orin.action.")?.lowercase() ?: return
        val id = intent.getStringExtra(GetrixDownloadService.EXTRA_ID) ?: ""
        GetrixBridge.emitAction(action, id)
    }
}

/**
 * Boot: a dataSync FGS cannot be started from BOOT_COMPLETED on
 * Android 15, so there is no auto-resume on reboot by design —
 * downloads resume on next app open. This only re-arms the bridge
 * context so a later share/notification action is not lost.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent?) {
        if (intent?.action == Intent.ACTION_BOOT_COMPLETED ||
            intent?.action == "android.intent.action.QUICKBOOT_POWERON"
        ) {
            YtDlpBridge.init(context)
        }
    }
}
