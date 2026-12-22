package com.getrix.orin

import android.content.Context
import android.content.Intent
import android.system.Os
import android.webkit.CookieManager
import android.webkit.WebStorage
import java.io.File

/**
 * In-app login cookies: the user signs in inside a WebView
 * ([LoginActivity]); the resulting cookies are exported to a
 * Netscape cookies.txt in app-private storage and passed to yt-dlp
 * as `--cookies <file>` by the Rust media layer.
 *
 * Security: the file lives under the app data dir (passed in from
 * Rust, which owns the canonical path), in a 0700 directory with
 * 0600 permissions, written atomically (tmp + rename). Cookie
 * values are never logged, returned to the UI, or sent anywhere
 * except yt-dlp's local read. [clear] deletes the file AND the
 * WebView cookie store, so logout is real.
 *
 * JNI entry points (crates/dm-media/src/android.rs):
 *   openLogin(Context, String url, String cookiesPath)
 *   clearLogin(Context)
 */
object LoginCookies {
    /** Hosts harvested in addition to every visited host, per site. */
    private val RELATED_HOSTS = mapOf(
        "youtube.com" to listOf(
            "www.youtube.com", "m.youtube.com", "music.youtube.com",
            "youtube-nocookie.com", "www.youtube-nocookie.com",
            "accounts.google.com", "www.google.com", "google.com",
        ),
        "google.com" to listOf(
            "accounts.google.com", "www.google.com",
            "www.youtube.com", "youtube.com",
        ),
    )

    /** Cookie names that prove a Google/YouTube sign-in happened. */
    private val AUTH_COOKIE_NAMES = setOf(
        "SAPISID", "__Secure-1PAPISID", "__Secure-3PAPISID",
        "SID", "HSID", "SSID", "APISID",
        "__Secure-1PSID", "__Secure-3PSID", "LOGIN_INFO",
    )

    @JvmStatic
    fun openLogin(context: Context, url: String, cookiesPath: String) {
        val intent = Intent(context, LoginActivity::class.java)
            .putExtra(LoginActivity.EXTRA_URL, url)
            .putExtra(LoginActivity.EXTRA_COOKIES_PATH, cookiesPath)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(intent)
    }

    /** Logout: drop WebView cookies/storage (file deletion is Rust's). */
    @JvmStatic
    fun clearLogin(context: Context) {
        runCatching {
            val manager = CookieManager.getInstance()
            manager.removeAllCookies(null)
            manager.flush()
        }
        runCatching { WebStorage.getInstance().deleteAllData() }
    }

    /**
     * Export cookies for [hosts] (visited + related) into the
     * Netscape file at [cookiesPath], merging with entries for
     * other sites already in the file. Returns the number of
     * cookies written for [hosts], or -1 on failure.
     *
     * CookieManager only exposes name=value pairs (no expiry/path/
     * secure attributes, HttpOnly included), so exported entries
     * use domain=.<host>, include-subdomains, path=/, secure, and a
     * one-year expiry. That is the standard approximation every
     * WebView-login exporter makes; yt-dlp re-saves the file with
     * real attributes as the site rotates cookies.
     */
    fun export(context: Context, cookiesPath: String, hosts: Collection<String>): Int {
        val manager = CookieManager.getInstance()
        manager.flush()
        val wanted = expandHosts(hosts)
        val fresh = LinkedHashMap<String, String>() // "domain\tname" -> line
        for (host in wanted) {
            val header = runCatching { manager.getCookie("https://$host/") }
                .getOrNull() ?: continue
            for (pair in header.split(';')) {
                val eq = pair.indexOf('=')
                if (eq <= 0) continue
                val name = pair.substring(0, eq).trim()
                val value = pair.substring(eq + 1).trim()
                if (name.isEmpty() || name.any { it.isWhitespace() || it == '\t' } ||
                    value.any { it == '\t' || it == '\n' || it == '\r' }
                ) {
                    continue
                }
                val domain = "." + host.removePrefix("www.")
                val expiry = System.currentTimeMillis() / 1000 + 365L * 24 * 3600
                // #HttpOnly_ prefix is how Netscape files mark HttpOnly;
                // CookieManager does not tell us, and yt-dlp sends the
                // cookie either way, so plain lines are correct here.
                fresh["$domain\t$name"] =
                    "$domain\tTRUE\t/\tTRUE\t$expiry\t$name\t$value"
            }
        }
        if (fresh.isEmpty()) return 0
        return runCatching {
            val file = File(cookiesPath)
            val dir = file.parentFile ?: return@runCatching -1
            dir.mkdirs()
            runCatching { Os.chmod(dir.absolutePath, 0b111_000_000) } // 0700
            // Keep other sites' entries; replace ours.
            val kept = if (file.isFile) {
                file.readLines().filter { line ->
                    if (line.isBlank() || line.startsWith("#")) {
                        false
                    } else {
                        val parts = line.split('\t')
                        parts.size < 7 || "${parts[0]}\t${parts[5]}" !in fresh
                    }
                }
            } else {
                emptyList()
            }
            val tmp = File(dir, file.name + ".tmp")
            tmp.writeText(
                buildString {
                    appendLine("# Netscape HTTP Cookie File")
                    appendLine("# Exported by Getrix in-app login. Keep private.")
                    kept.forEach { appendLine(it) }
                    fresh.values.forEach { appendLine(it) }
                },
            )
            runCatching { Os.chmod(tmp.absolutePath, 0b110_000_000) } // 0600
            if (!tmp.renameTo(file)) {
                tmp.copyTo(file, overwrite = true)
                tmp.delete()
                runCatching { Os.chmod(file.absolutePath, 0b110_000_000) }
            }
            fresh.size
        }.getOrDefault(-1)
    }

    /** True when a Google/YouTube auth cookie is present. */
    fun hasAuthCookie(hosts: Collection<String>): Boolean {
        val manager = CookieManager.getInstance()
        return expandHosts(hosts).any { host ->
            val header = runCatching { manager.getCookie("https://$host/") }
                .getOrNull() ?: return@any false
            header.split(';').any { pair ->
                pair.substringBefore('=').trim() in AUTH_COOKIE_NAMES
            }
        }
    }

    /** Visited hosts + www/parent variants + known related hosts. */
    fun expandHosts(hosts: Collection<String>): Set<String> {
        val out = LinkedHashSet<String>()
        for (raw in hosts) {
            val host = raw.lowercase().trim().trimEnd('.')
            if (host.isEmpty() || !host.contains('.')) continue
            out.add(host)
            if (host.startsWith("www.")) out.add(host.removePrefix("www."))
            else out.add("www.$host")
            // Parent domain (accounts.example.com -> example.com),
            // but never a bare public suffix.
            val labels = host.split('.')
            if (labels.size > 2) out.add(labels.drop(1).joinToString("."))
            for ((site, related) in RELATED_HOSTS) {
                if (host == site || host.endsWith(".$site")) out.addAll(related)
            }
        }
        return out
    }
}
