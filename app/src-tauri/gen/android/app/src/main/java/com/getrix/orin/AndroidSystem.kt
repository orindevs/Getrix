package com.getrix.orin

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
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
        notify(context, 2000 + (title.hashCode() and 0x3FF), notification)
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
        val retryIntent = Intent(context, DownloadActionReceiver::class.java)
            .setAction(GetrixDownloadService.ACTION_RETRY)
            .putExtra(GetrixDownloadService.EXTRA_ID, downloadId)
        val retry = PendingIntent.getBroadcast(
            context,
            3000 + (downloadId.hashCode() and 0x3FF),
            retryIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val openApp = PendingIntent.getActivity(
            context,
            1,
            openAppIntent(context),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(context, CHANNEL_FAILED)
            .setSmallIcon(android.R.drawable.stat_notify_error)
            .setContentTitle(title.ifEmpty { "Download failed" })
            .setContentText("Download failed")
            .setAutoCancel(true)
            .setContentIntent(openApp)
            .addAction(0, "Retry", retry)
            .build()
        notify(context, 3000 + (downloadId.hashCode() and 0x3FF), notification)
    }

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
        // POST_NOTIFICATIONS may be denied; never crash the Rust caller.
        runCatching { NotificationManagerCompat.from(context).notify(id, notification) }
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
