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
    // Safe areas: edge-to-edge draws under the status bar and the
    // system navigation (gesture bar or 3-button nav). Do NOT pad
    // the content view: the WebView viewport then shrinks but CSS
    // position:fixed still anchors to the full window, so the
    // bottom nav floated a whole nav-bar height too high (Qasim
    // 2026-12-22, 3-button screenshot). Instead publish the real
    // insets as CSS variables (dp) and let the stylesheet place
    // header/nav/sheets exactly inset + a small margin. CSS
    // env(safe-area-inset-*) is 0 in Android WebView, hence this.
    val content = findViewById<android.view.View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { _, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.statusBars()
          or WindowInsetsCompat.Type.navigationBars()
          or WindowInsetsCompat.Type.displayCutout(),
      )
      publishInsets(content, bars)
      insets
    }
    ViewCompat.requestApplyInsets(content)
    // Software rendering for this activity (AndroidManifest
    // hardwareAccelerated=false): GPU tile rasterisation in the
    // WebView duplicated/ghosted Home tiles on scroll (Revyl
    // Pixel 7, Qasim's screenshots 2026-12-22). CPU raster +
    // document scrolling + solid surfaces renders clean.
    // Cold-start share/view intent; queued in GetrixBridge until the
    // Rust side registers its listener.
    GetrixBridge.handleIntent(this, intent)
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
