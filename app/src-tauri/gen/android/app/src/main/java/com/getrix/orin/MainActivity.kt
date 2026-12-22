package com.getrix.orin

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts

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
