package com.getrix.app

import android.content.Intent
import android.os.Bundle
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    YtDlpBridge.init(this)
    super.onCreate(savedInstanceState)
    // Cold-start share/view intent; queued in GetrixBridge until the
    // Rust side registers its listener.
    GetrixBridge.handleIntent(this, intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    GetrixBridge.handleIntent(this, intent)
  }
}
