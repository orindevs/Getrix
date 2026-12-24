package com.getrix.orin

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import android.graphics.Bitmap

/**
 * Foreground service (dataSync) keeping the Rust engine alive while
 * downloads run, with a partial wake lock so transfers continue with
 * the screen off. Started/updated from Rust via AndroidSystem,
 * stopped when no download is active or paused.
 * Android 15 caps dataSync FGS at 6h/24h: onTimeout() queues
 * pause-all for Rust and stops; the user resumes from the app.
 * Notification actions queue into GetrixBridge for Rust to drain:
 * pause/resume/cancel/retry (+ download id extra, "" = all), stop.
 */
class GetrixDownloadService : Service() {
    private var wakeLock: PowerManager.WakeLock? = null

    /** Download the real thumbnail once; re-post with large icon. */
    private fun fetchThumb(url: String) {
        cachedThumbUrl = url
        Thread {
            // Bounded fetch+decode (audit Android low: unbounded
            // remote thumbnail decode is an OOM vector).
            val bmp = FileActions.fetchBoundedBitmap(url, 256)
            if (bmp != null) {
                cachedThumb = FileActions.scaleDown(bmp, 256)
                // Refresh the ongoing notification with the large icon.
                val manager = getSystemService(NotificationManager::class.java)
                lastTitle?.let { title ->
                    runCatching {
                        manager.notify(
                            NOTIF_ID,
                            buildNotification(title, lastPercent, lastPaused, lastDetail),
                        )
                    }
                }
            }
        }.start()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        YtDlpBridge.init(this)
        when (intent?.action) {
            ACTION_PAUSE, ACTION_RESUME, ACTION_CANCEL, ACTION_RETRY -> {
                val action = intent.action!!.removePrefix("com.getrix.orin.action.").lowercase()
                val id = intent.getStringExtra(EXTRA_ID)
                    ?: intent.getLongExtra(EXTRA_ID, -1L)
                        .let { if (it < 0) "" else it.toString() }
                GetrixBridge.emitAction(action, id)
                return START_STICKY
            }
            ACTION_STOP -> {
                releaseWakeLock()
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                return START_NOT_STICKY
            }
        }
        val title = intent?.getStringExtra(EXTRA_TITLE) ?: "Downloading"
        val percent = intent?.getIntExtra(EXTRA_PERCENT, -1) ?: -1
        val paused = intent?.getBooleanExtra(EXTRA_PAUSED, false) ?: false
        val detail = intent?.getStringExtra(EXTRA_DETAIL) ?: ""
        val thumbUrl = intent?.getStringExtra(EXTRA_THUMB) ?: ""
        if (thumbUrl.startsWith("http") && thumbUrl != cachedThumbUrl) {
            fetchThumb(thumbUrl)
        }
        val notification = buildNotification(title, percent, paused, detail)
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        } else {
            startForeground(NOTIF_ID, notification)
        }
        acquireWakeLock()
        return START_STICKY
    }

    // Android 15 dataSync timeout (API 35): checkpoint + stop cleanly.
    override fun onTimeout(startId: Int) {
        GetrixBridge.emitAction("pause", "")
        releaseWakeLock()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf(startId)
    }

    override fun onDestroy() {
        releaseWakeLock()
        super.onDestroy()
    }

    private fun acquireWakeLock() {
        if (wakeLock?.isHeld == true) return
        val pm = getSystemService(PowerManager::class.java) ?: return
        wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "getrix:download")
            .apply {
                setReferenceCounted(false)
                // Bounded by the 6h dataSync FGS cap; released on stop.
                acquire(6 * 60 * 60 * 1000L)
            }
    }

    private fun releaseWakeLock() {
        runCatching { if (wakeLock?.isHeld == true) wakeLock?.release() }
        wakeLock = null
    }

    private fun actionIntent(action: String, requestCode: Int): PendingIntent {
        // Broadcast, not getService: if the system killed the FGS
        // but left the notification, a service PendingIntent would
        // restart it in the background and it must call
        // startForeground within seconds or crash. The receiver
        // queues the action for Rust exactly like Retry does.
        val intent = Intent(this, DownloadActionReceiver::class.java).setAction(action)
        return PendingIntent.getBroadcast(
            this, requestCode, intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun buildNotification(
        title: String,
        percent: Int,
        paused: Boolean,
        detail: String,
    ): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_ID, "Downloads", NotificationManager.IMPORTANCE_LOW)
                .apply { description = "Active download progress" },
        )
        val openApp = PendingIntent.getActivity(
            this, 0,
            Intent(this, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val text = detail.ifEmpty {
            if (paused) "Paused" else if (percent in 0..100) "$percent%" else "Downloading\u2026"
        }
        lastTitle = title; lastPercent = percent; lastPaused = paused; lastDetail = detail
        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(title)
            .setContentText(text)
            .setProgress(100, percent.coerceIn(0, 100), percent < 0 && !paused)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            // Lock screen: generic public version only; the real
            // title/detail stay private (audit Android low).
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(
                NotificationCompat.Builder(this, CHANNEL_ID)
                    .setSmallIcon(R.mipmap.ic_launcher)
                    .setContentTitle("Getrix")
                    .setContentText("Downloading…")
                    .build(),
            )
            // Show as soon as the download starts, not after
            // Android's deferred-FGS-notification delay.
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setContentIntent(openApp)
            .addAction(
                0, if (paused) "Resume" else "Pause",
                actionIntent(if (paused) ACTION_RESUME else ACTION_PAUSE, 1),
            )
            .addAction(0, "Cancel", actionIntent(ACTION_CANCEL, 2))
        cachedThumb?.let { builder.setLargeIcon(it) }
        return builder.build()
    }

    companion object {
        const val NOTIF_ID = 1001
        const val CHANNEL_ID = "downloads"
        const val ACTION_PAUSE = "com.getrix.orin.action.PAUSE"
        const val ACTION_RESUME = "com.getrix.orin.action.RESUME"
        const val ACTION_CANCEL = "com.getrix.orin.action.CANCEL"
        const val ACTION_RETRY = "com.getrix.orin.action.RETRY"
        const val ACTION_STOP = "com.getrix.orin.action.STOP"
        const val EXTRA_TITLE = "title"
        const val EXTRA_PERCENT = "percent"
        const val EXTRA_PAUSED = "paused"
        const val EXTRA_DETAIL = "detail"
        const val EXTRA_ID = "download_id"
        const val EXTRA_THUMB = "thumbnail_url"
        @Volatile private var cachedThumb: Bitmap? = null
        @Volatile private var cachedThumbUrl: String = ""
        @Volatile private var lastTitle: String? = null
        @Volatile private var lastPercent: Int = -1
        @Volatile private var lastPaused: Boolean = false
        @Volatile private var lastDetail: String = ""

        /** Start/update the FGS notification. Call on progress (throttled by caller). */
        fun update(
            context: Context,
            title: String,
            percent: Int,
            paused: Boolean = false,
            detail: String = "",
            thumbnailUrl: String = "",
        ) {
            val intent = Intent(context, GetrixDownloadService::class.java)
                .putExtra(EXTRA_TITLE, title)
                .putExtra(EXTRA_PERCENT, percent)
                .putExtra(EXTRA_PAUSED, paused)
                .putExtra(EXTRA_DETAIL, detail)
                .putExtra(EXTRA_THUMB, thumbnailUrl)
            ContextCompat.startForegroundService(context, intent)
        }

        fun stop(context: Context) {
            // stopService is safe from the background and when not running.
            runCatching {
                context.stopService(Intent(context, GetrixDownloadService::class.java))
            }
        }
    }
}
