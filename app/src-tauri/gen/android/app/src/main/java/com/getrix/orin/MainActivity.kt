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

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    YtDlpBridge.init(this)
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
    GetrixBridge.handleIntent(this, intent)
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

  override fun onResume() {
    super.onResume()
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
    GetrixBridge.handleIntent(this, intent)
  }
}
