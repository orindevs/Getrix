package com.getrix.orin

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  // SAF folder picker (Settings > Storage). OpenDocumentTree grants
  // read+write+persistable; StorageFolder.onPicked persists the grant
  // with takePersistableUriPermission so it survives restarts.
  // Registered as a property so it exists before onCreate/STARTED.
  private val treePicker =
    registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri: Uri? ->
      StorageFolder.onPicked(this, uri)
    }

  // POST_NOTIFICATIONS is a runtime permission on Android 13+:
  // without this request the manifest declaration alone leaves
  // every download/completion notification silently suppressed
  // (1.0.4 phone bug). Registered as a property like treePicker.
  private val notificationPermission =
    registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
      android.util.Log.i("GetrixNotify", "POST_NOTIFICATIONS granted=$granted")
    }

  private fun requestNotificationPermissionIfNeeded() {
    if (android.os.Build.VERSION.SDK_INT < 33) return
    if (checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) ==
      android.content.pm.PackageManager.PERMISSION_GRANTED
    ) return
    // Ask on a normal launch, and again only while Android still
    // allows a rationale re-ask; never nag after a hard denial
    // (Settings shows an "Open notification settings" button then).
    val prefs = getSharedPreferences("getrix_notify", MODE_PRIVATE)
    val asked = prefs.getBoolean("asked", false)
    if (asked && !shouldShowRequestPermissionRationale(
        android.Manifest.permission.POST_NOTIFICATIONS,
      )
    ) return
    prefs.edit().putBoolean("asked", true).apply()
    runCatching {
      notificationPermission.launch(android.Manifest.permission.POST_NOTIFICATIONS)
    }
  }

  // True while this launch is a cold quick-sheet Start: the window
  // stays invisible and the task goes straight to the back so the
  // user remains in the app they shared from (1.0.4). Restored on
  // the next normal resume.
  private var quickHidden: Boolean = false
  private var quickResumeSeen: Boolean = false

  /** Fresh persisted quick-start (written only by the sheet's
   *  Start tap). Intent extras are NEVER trusted for this:
   *  MainActivity is exported, so any app could forge the extra
   *  and silently start downloads (audit 2026-12-24 High 1). */
  private fun freshPendingQuickStart(): String? {
    val prefs = getSharedPreferences("getrix_quick", MODE_PRIVATE)
    val req = prefs.getString("pendingQuickStart", null) ?: return null
    val at = prefs.getLong("pendingQuickStartAt", 0L)
    if (System.currentTimeMillis() - at > 15 * 60 * 1000L) {
      prefs.edit().remove("pendingQuickStart")
        .remove("pendingQuickStartAt").apply()
      return null
    }
    return req
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    GetrixBridge.coreRunning = true
    GetrixBridge.appContext = applicationContext
    val quickCold = freshPendingQuickStart() != null
    if (quickCold) {
      // BEFORE super.onCreate / first paint: transparent window and
      // move the task behind the previous app immediately. The
      // Rust core still boots (setup + poller) in the background
      // under the foreground service.
      quickHidden = true
      runCatching {
        window.setBackgroundDrawable(
          android.graphics.drawable.ColorDrawable(android.graphics.Color.TRANSPARENT),
        )
        window.decorView.alpha = 0f
      }
      moveTaskToBack(true)
    }
    enableEdgeToEdge()
    YtDlpBridge.init(this)
    AndroidSystem.ensureChannels(this)
    // Never during a hidden quick-share launch: the permission
    // dialog would appear over the app the user shared from.
    // The next normal open asks instead.
    if (!quickCold) requestNotificationPermissionIfNeeded()
    // Silent GitHub release check on every app open + periodic job.
    AppUpdater.onAppOpen(this)
    StorageFolder.attachPicker(treePicker)
    super.onCreate(savedInstanceState)
    // Safe areas (Qasim phone, Android 17 OriginOS, 2026-12-22):
    // CSS-variable insets alone were NOT enough — scrolling content
    // slid under the transparent status panel and the header sat
    // inside it. Robust fix: pad the content view by the real
    // window insets so the WebView viewport itself starts below
    // the status bar and ends above the navigation bar (gesture
    // or 3-button). CSS must then NOT add the insets again (that
    // double-count floated the bottom nav a nav-bar height too
    // high); the stylesheet now uses plain small margins only.
    // Insets are still published as CSS vars for diagnostics.
    val content = findViewById<android.view.View>(android.R.id.content)
    val night = (resources.configuration.uiMode and
      android.content.res.Configuration.UI_MODE_NIGHT_MASK) ==
      android.content.res.Configuration.UI_MODE_NIGHT_YES
    content.setBackgroundColor(
      if (night) android.graphics.Color.rgb(0x12, 0x12, 0x16)
      else android.graphics.Color.rgb(0xF6, 0xF1, 0xE8),
    )
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.statusBars()
          or WindowInsetsCompat.Type.navigationBars()
          or WindowInsetsCompat.Type.displayCutout(),
      )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      android.util.Log.i(
        "GetrixInsets",
        "applied padding l=${bars.left} t=${bars.top} r=${bars.right} b=${bars.bottom}",
      )
      publishInsets(content, bars)
      insets
    }
    ViewCompat.requestApplyInsets(content)
    hideWebViewScrollbars(content)
    // Hardware rendering ON (2026-12-22 evening): CPU raster fixed
    // the tile-ghosting but scrolling was visibly janky on Qasim's
    // phone. The ghosting triggers are gone from the stylesheet
    // (no backdrop-filter, no entrance animations, no horizontal
    // chip scroller, document root scrolling, near-solid surfaces,
    // contained list rows, light shadows on scrolling cards), so
    // GPU raster is safe again and scrolls at display rate.
    // Cold-start share/view intent; queued in GetrixBridge until the
    // Rust side registers its listener.
    dispatchIntent(intent)
  }

  private fun dispatchIntent(intent: Intent?) {
    if (handleQuickStart()) return
    if (handlePendingOpenLink()) return
    // Unconsented SEND text sent straight to this exported
    // activity (bypassing the share chooser) goes to the quick
    // sheet, where the user taps Start — never straight to the
    // core. Torrent streams keep the in-app flow (visible UI).
    if ((intent?.action == Intent.ACTION_SEND ||
        intent?.action == Intent.ACTION_SEND_MULTIPLE) &&
      intent.type?.startsWith("text/") == true
    ) {
      val sheet = Intent(this, QuickShareActivity::class.java).apply {
        action = intent.action
        type = intent.type
        putExtra(Intent.EXTRA_TEXT, intent.getStringExtra(Intent.EXTRA_TEXT))
        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
      }
      runCatching { startActivity(sheet) }
      return
    }
    GetrixBridge.handleIntent(this, intent)
  }

  /** Link handed over by the quick sheet via private prefs
   *  (quick download disabled, or a .torrent file for the in-app
   *  sheet). One-shot and short-lived, like the quick-start. */
  private fun handlePendingOpenLink(): Boolean {
    val prefs = getSharedPreferences("getrix_quick", MODE_PRIVATE)
    val link = prefs.getString("pendingOpenLink", null) ?: return false
    val at = prefs.getLong("pendingOpenLinkAt", 0L)
    prefs.edit().remove("pendingOpenLink").remove("pendingOpenLinkAt").apply()
    if (System.currentTimeMillis() - at > 15 * 60 * 1000L) return false
    if (!QuickShareActivity.isSheetLink(this, link) &&
      !link.startsWith("getrix://")
    ) {
      return false
    }
    GetrixBridge.emitLink(link, "quick-share-open")
    return true
  }

  // No visible scrollbar anywhere (Qasim, 2026-12-22): the native
  // WebView scrollbar overlays the CSS one, so disable it (and the
  // overscroll glow) on the WebView itself. CSS hides the rest.
  // WebView may not exist yet at onCreate; retry like publishInsets.
  private fun hideWebViewScrollbars(root: android.view.View) {
    for (delay in longArrayOf(0, 400, 1200, 3000)) {
      root.postDelayed({
        findWebView(root)?.let { web ->
          web.isVerticalScrollBarEnabled = false
          web.isHorizontalScrollBarEnabled = false
          web.scrollBarStyle = android.view.View.SCROLLBARS_INSIDE_OVERLAY
          web.overScrollMode = android.view.View.OVER_SCROLL_NEVER
          web.setLayerType(android.view.View.LAYER_TYPE_HARDWARE, null)
        }
      }, delay)
    }
  }

  private fun publishInsets(root: android.view.View, bars: androidx.core.graphics.Insets) {
    val density = resources.displayMetrics.density
    fun dp(px: Int) = (px / density).toInt()
    val js = "document.documentElement.style.setProperty('--sys-inset-top','${dp(bars.top)}px');" +
      "document.documentElement.style.setProperty('--sys-inset-bottom','${dp(bars.bottom)}px');" +
      "document.documentElement.style.setProperty('--sys-inset-left','${dp(bars.left)}px');" +
      "document.documentElement.style.setProperty('--sys-inset-right','${dp(bars.right)}px');"
    // Page may not be loaded when insets first arrive; retry a few
    // times so the variables land once the SPA document exists.
    for (delay in longArrayOf(0, 400, 1200, 3000)) {
      root.postDelayed({
        findWebView(root)?.evaluateJavascript(js, null)
      }, delay)
    }
  }

  private fun findWebView(view: android.view.View): android.webkit.WebView? {
    if (view is android.webkit.WebView) return view
    if (view is android.view.ViewGroup) {
      for (i in 0 until view.childCount) {
        findWebView(view.getChildAt(i))?.let { return it }
      }
    }
    return null
  }

  // Seal-style quick sheet confirmed a download: queue it for the UI
  // store (starts directly, no add sheet), then move Getrix to the
  // back so the user lands back in the app they shared from.
  private fun handleQuickStart(): Boolean {
    // Private-prefs copy only (see freshPendingQuickStart). The
    // request is re-validated here — scheme/host/Play allowlist/
    // bounds — before the core executes it.
    val req = freshPendingQuickStart() ?: return false
    val prefs = getSharedPreferences("getrix_quick", MODE_PRIVATE)
    prefs.edit().remove("pendingQuickStart")
      .remove("pendingQuickStartAt").apply()
    if (!QuickShareActivity.isValidQuickRequest(this, req)) {
      android.util.Log.w("GetrixQuick", "dropping invalid quick-start request")
      return true
    }
    android.util.Log.i("GetrixQuick", "MainActivity quick-start received")
    // FGS while foreground so the background download (executed by
    // the Rust core poller, not the WebView) survives moveTaskToBack.
    runCatching {
      GetrixDownloadService.update(this, "Downloading", -1, false, "Starting…")
    }.onFailure { android.util.Log.w("GetrixQuick", "FGS start failed", it) }
    GetrixBridge.emitLink(req, "quick-share")
    // Immediately to the back — the old 4 s delay landed the user
    // inside Getrix (1.0.4 root cause). Core poller executes the
    // request in the background under the FGS.
    quickHidden = true
    runCatching { window.decorView.alpha = 0f }
    moveTaskToBack(true)
    return true
  }

  // Mirror Quick download settings (WebView localStorage) into prefs
  // the native QuickShareActivity sheet can read before the app opens.
  private fun syncQuickSettings() {
    val root = findViewById<android.view.View>(android.R.id.content) ?: return
    root.postDelayed({
      findWebView(root)?.evaluateJavascript(
        "localStorage.getItem('getrix-quick-settings')",
      ) { raw ->
        try {
          val json = org.json.JSONObject(
            org.json.JSONTokener(raw).nextValue() as? String ?: return@evaluateJavascript,
          )
          getSharedPreferences("getrix_quick", MODE_PRIVATE).edit()
            .putBoolean("enabled", json.optBoolean("enabled", true))
            .putString("defaultQuality", json.optString("defaultQuality", "best"))
            .putBoolean("autoStart", json.optBoolean("autoStart", false))
            .putBoolean("autoProbe", json.optBoolean("autoProbe", true))
            .putBoolean("showThumbnail", json.optBoolean("showThumbnail", true))
            .putBoolean("closeAfterStart", json.optBoolean("closeAfterStart", true))
            .apply()
        } catch (t: Throwable) { /* defaults stay */ }
      }
    }, 600)
  }

  override fun onResume() {
    super.onResume()
    if (quickHidden) {
      // A later normal open: restore visibility. The quick launch
      // itself resumes once before moveTaskToBack settles; stay in
      // the back for that first resume, restore on the next.
      if (quickResumeSeen) {
        quickHidden = false
        quickResumeSeen = false
        runCatching { window.decorView.alpha = 1f }
      } else {
        quickResumeSeen = true
        moveTaskToBack(true)
      }
    }
    syncQuickSettings()
    // Re-apply insets after resume (nav mode / rotation changes).
    findViewById<android.view.View>(android.R.id.content)?.let {
      ViewCompat.requestApplyInsets(it)
    }
  }

  override fun onDestroy() {
    StorageFolder.detachPicker(treePicker)
    super.onDestroy()
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    dispatchIntent(intent)
  }
}
