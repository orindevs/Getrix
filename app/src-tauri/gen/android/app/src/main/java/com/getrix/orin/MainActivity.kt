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
    // system navigation (gesture bar or 3-button nav, Qasim uses the
    // other type). Pad the content view by the real window insets so
    // no screen/sheet/nav/FAB ever sits under either bar, whichever
    // navigation type the phone uses. CSS env(safe-area-inset-*) is
    // 0 in Android WebView, so this native padding is the guarantee;
    // CSS padding remains as the visual spacing on top.
    val content = findViewById<android.view.View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.statusBars()
          or WindowInsetsCompat.Type.navigationBars()
          or WindowInsetsCompat.Type.displayCutout(),
      )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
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
