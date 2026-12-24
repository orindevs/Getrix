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
    /**
     * True once MainActivity has booted the Rust core in this
     * process (1.0.4). Quick-sheet Start then hands the request
     * straight to the core poller via [emitLink] and returns to the
     * previous app — MainActivity is never brought to the
     * foreground. Process death resets it (static), and the cold
     * path boots MainActivity invisibly instead.
     */
    @Volatile
    var coreRunning: Boolean = false

    /** App context for clearing the persisted quick-start on drain. */
    @Volatile
    var appContext: android.content.Context? = null
    interface Listener {
        fun onIncomingLink(link: String, source: String)
        fun onDownloadAction(action: String, downloadId: String)
    }

    private val listeners = CopyOnWriteArrayList<Listener>()
    private val pendingLinks = mutableListOf<String>()
    private val pendingActions = mutableListOf<Pair<String, String>>()

    // Bounded queues (audit 2026-12-24, Android low): exported
    // activities let any app enqueue links/actions; without a cap
    // that is an unbounded memory/queue-growth vector. Oldest
    // entries are dropped past the cap.
    private const val MAX_PENDING_LINKS = 50
    private const val MAX_PENDING_ACTIONS = 100
    private const val MAX_LINK_CHARS = 64 * 1024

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
        if (link.length > MAX_LINK_CHARS) return
        // `getrixquick:` requests are executed by the core without
        // further consent, so only the quick sheet's own Start tap
        // (source "quick-share", after validation) may emit one.
        // Anything arriving via an exported intent is dropped here
        // even if an intake path missed it.
        if (link.startsWith("getrixquick:") && source != "quick-share") return
        if (listeners.isEmpty()) {
            while (pendingLinks.size >= MAX_PENDING_LINKS) pendingLinks.removeAt(0)
            pendingLinks.add(link)
        } else listeners.forEach { it.onIncomingLink(link, source) }
    }

    @Synchronized
    fun emitAction(action: String, downloadId: String) {
        if (listeners.isEmpty()) {
            while (pendingActions.size >= MAX_PENDING_ACTIONS) pendingActions.removeAt(0)
            pendingActions.add(action to downloadId)
        } else listeners.forEach { it.onDownloadAction(action, downloadId) }
    }

    /** Legacy numeric id (-1 = all); Rust ids are strings, "" = all. */
    fun emitAction(action: String, downloadId: Long) =
        emitAction(action, if (downloadId < 0) "" else downloadId.toString())

    @JvmStatic
    @Synchronized
    fun drainLinksJson(): String {
        val out = JSONArray(pendingLinks)
        val hadQuick = pendingLinks.any { it.startsWith("getrixquick:") }
        pendingLinks.clear()
        if (hadQuick) {
            // The core has the request now; the persisted copy must
            // not re-execute on the next app open.
            runCatching {
                appContext?.getSharedPreferences("getrix_quick", android.content.Context.MODE_PRIVATE)
                    ?.edit()?.remove("pendingQuickStart")?.remove("pendingQuickStartAt")?.apply()
            }
        }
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
