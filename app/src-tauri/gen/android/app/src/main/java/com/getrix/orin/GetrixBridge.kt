package com.getrix.orin

import android.content.Intent
import java.util.concurrent.CopyOnWriteArrayList
import org.json.JSONArray
import org.json.JSONObject

/**
 * Bridge between Android (Kotlin) and the Rust core. Rust drains the
 * queues over JNI (crates/dm-media/src/android.rs):
 *   drainLinksJson()   -> JSON array of link strings
 *   drainActionsJson() -> JSON array of {"action":..,"id":..}
 * Events arriving before Rust polls (cold-start share intent,
 * notification action while the UI is closed) are queued, never dropped.
 * An empty action id means "all downloads" on the Rust side.
 */
object GetrixBridge {
    interface Listener {
        fun onIncomingLink(link: String, source: String)
        fun onDownloadAction(action: String, downloadId: String)
    }

    private val listeners = CopyOnWriteArrayList<Listener>()
    private val pendingLinks = mutableListOf<String>()
    private val pendingActions = mutableListOf<Pair<String, String>>()

    @Synchronized
    fun register(listener: Listener) {
        listeners.add(listener)
        pendingLinks.forEach { listener.onIncomingLink(it, "queued") }
        pendingActions.forEach { (a, id) -> listener.onDownloadAction(a, id) }
        pendingLinks.clear(); pendingActions.clear()
    }

    @Synchronized
    fun unregister(listener: Listener) { listeners.remove(listener) }

    @Synchronized
    fun emitLink(link: String, source: String) {
        if (listeners.isEmpty()) pendingLinks.add(link)
        else listeners.forEach { it.onIncomingLink(link, source) }
    }

    @Synchronized
    fun emitAction(action: String, downloadId: String) {
        if (listeners.isEmpty()) pendingActions.add(action to downloadId)
        else listeners.forEach { it.onDownloadAction(action, downloadId) }
    }

    /** Legacy numeric id (-1 = all); Rust ids are strings, "" = all. */
    fun emitAction(action: String, downloadId: Long) =
        emitAction(action, if (downloadId < 0) "" else downloadId.toString())

    @JvmStatic
    @Synchronized
    fun drainLinksJson(): String {
        val out = JSONArray(pendingLinks)
        pendingLinks.clear()
        return out.toString()
    }

    @JvmStatic
    @Synchronized
    fun drainActionsJson(): String {
        val out = JSONArray()
        pendingActions.forEach { (action, id) ->
            out.put(JSONObject().put("action", action).put("id", id))
        }
        pendingActions.clear()
        return out.toString()
    }

    /** Called from MainActivity.onCreate/onNewIntent. Returns true if consumed. */
    fun handleIntent(context: android.content.Context, intent: Intent?): Boolean {
        val link = ShareIntake.extract(context, intent) ?: return false
        emitLink(link, intent?.action ?: "unknown")
        return true
    }
}
