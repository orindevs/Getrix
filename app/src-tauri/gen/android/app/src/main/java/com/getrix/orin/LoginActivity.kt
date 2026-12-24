package com.getrix.orin

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Color
import android.os.Bundle
import android.view.Gravity
import android.webkit.CookieManager
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import java.io.File
import java.net.URI

/**
 * In-app sign-in: a plain WebView the user logs into (YouTube or
 * any site). Getrix never sees the password — it only exports the
 * resulting cookies (see [LoginCookies]) when the user taps
 * "Save & done". There is no auto-export on exit.
 *
 * Origin safety (audit 2026-12-24 Medium 12): HTTPS only (an
 * http:// start URL is upgraded, cleartext navigation and mixed
 * content are blocked), the current host is always shown in the
 * bar above the page, and navigation is host-locked to the start
 * site (same registrable domain, plus Google/YouTube auth hosts
 * for those logins) so a page cannot silently bounce the user to
 * a look-alike phishing origin.
 *
 * Google rejects sign-in from WebViews that identify as embedded
 * ("disallowed_useragent"), so the UA is the stock WebView UA with
 * the "; wv" marker removed — the same approach other yt-dlp
 * Android front-ends use. A challenge can still appear; the user
 * can retry or use another site login.
 */
class LoginActivity : Activity() {
    private lateinit var webView: WebView
    private lateinit var originView: TextView
    private var cookiesPath: String = ""
    private var startHost: String = ""
    private val visitedHosts = LinkedHashSet<String>()

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // HTTPS only: upgrade an http:// start URL, reject the rest.
        val requested = intent.getStringExtra(EXTRA_URL)?.trim().orEmpty()
        val startUrl = when {
            requested.startsWith("https://") -> requested
            requested.startsWith("http://") ->
                "https://" + requested.removePrefix("http://")
            else -> "https://www.youtube.com/"
        }
        cookiesPath = intent.getStringExtra(EXTRA_COOKIES_PATH)
            ?.takeIf { it.isNotBlank() }
            ?: File(filesDir, "login-cookies/cookies.txt").absolutePath
        startHost = hostOf(startUrl) ?: ""
        if (startHost.isNotEmpty()) visitedHosts.add(startHost)

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.rgb(24, 18, 14))
        }
        val bar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(24, 16, 24, 16)
        }
        val title = TextView(this).apply {
            text = "Sign in"
            textSize = 17f
            setTextColor(Color.rgb(245, 237, 228))
            layoutParams = LinearLayout.LayoutParams(0, -2, 1f)
        }
        val done = Button(this).apply {
            text = "Save & done"
            setOnClickListener { saveAndFinish() }
        }
        val close = Button(this).apply {
            text = "Close"
            setOnClickListener { finish() }
        }
        bar.addView(title)
        bar.addView(done)
        bar.addView(close)
        root.addView(bar)
        // Always-visible origin: the user can see exactly which
        // site is asking for their password.
        originView = TextView(this).apply {
            text = "Secure connection · $startHost"
            textSize = 13f
            setTextColor(Color.rgb(190, 175, 155))
            setPadding(24, 0, 24, 12)
            maxLines = 1
            ellipsize = android.text.TextUtils.TruncateAt.MIDDLE
        }
        root.addView(originView)

        webView = WebView(this).apply {
            layoutParams = LinearLayout.LayoutParams(-1, 0, 1f)
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.databaseEnabled = true
            settings.cacheMode = WebSettings.LOAD_DEFAULT
            settings.mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            @Suppress("DEPRECATION")
            settings.saveFormData = false
            settings.allowFileAccess = false
            settings.allowContentAccess = false
            settings.allowFileAccessFromFileURLs = false
            settings.allowUniversalAccessFromFileURLs = false
            settings.userAgentString =
                settings.userAgentString.replace("; wv)", ")")
            webChromeClient = WebChromeClient()
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    view: WebView,
                    request: WebResourceRequest,
                ): Boolean {
                    val url = request.url
                    val scheme = url.scheme?.lowercase()
                    // HTTPS only, host-locked (see class doc). App
                    // deep links (intent:, market:, ...) and
                    // cleartext are dropped, never followed.
                    if (scheme != "https") return true
                    val host = url.host?.lowercase() ?: return true
                    if (!isAllowedHost(host)) {
                        Toast.makeText(
                            this@LoginActivity,
                            "Blocked sign-in navigation to $host",
                            Toast.LENGTH_SHORT,
                        ).show()
                        return true
                    }
                    return false
                }

                override fun onPageStarted(
                    view: WebView,
                    url: String,
                    favicon: android.graphics.Bitmap?,
                ) {
                    hostOf(url)?.let { host ->
                        originView.text = "Secure connection · $host"
                    }
                }

                override fun onPageFinished(view: WebView, url: String) {
                    hostOf(url)?.let { host ->
                        if (isAllowedHost(host)) visitedHosts.add(host)
                        originView.text = "Secure connection · $host"
                    }
                    CookieManager.getInstance().flush()
                }
            }
        }
        CookieManager.getInstance().setAcceptCookie(true)
        CookieManager.getInstance().setAcceptThirdPartyCookies(webView, true)
        root.addView(webView)
        setContentView(root)
        webView.loadUrl(startUrl)
    }

    private fun saveAndFinish() {
        val count = LoginCookies.export(this, cookiesPath, visitedHosts)
        Toast.makeText(
            this,
            when {
                count > 0 -> "Signed in — cookies saved for downloads"
                count == 0 -> "No cookies found yet — finish signing in first"
                else -> "Could not save cookies"
            },
            Toast.LENGTH_SHORT,
        ).show()
        if (count > 0) finish()
    }

    override fun onPause() {
        super.onPause()
        // No auto-export on exit (audit Medium 13): cookies leave
        // the WebView only when the user taps "Save & done".
        if (::webView.isInitialized) webView.onPause()
    }

    override fun onResume() {
        super.onResume()
        if (::webView.isInitialized) webView.onResume()
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        if (::webView.isInitialized && webView.canGoBack()) webView.goBack()
        else super.onBackPressed()
    }

    override fun onDestroy() {
        if (::webView.isInitialized) {
            (webView.parent as? LinearLayout)?.removeView(webView)
            webView.destroy()
        }
        super.onDestroy()
    }

    private fun hostOf(url: String): String? =
        runCatching { URI(url).host?.lowercase() }.getOrNull()

    /** Host lock: the start site (same registrable domain) plus,
     *  for Google/YouTube logins, the auth hosts that flow needs. */
    private fun isAllowedHost(host: String): Boolean {
        if (startHost.isEmpty()) return false
        if (registrableDomain(host) == registrableDomain(startHost)) return true
        val googleFlow = registrableDomain(startHost) in
            setOf("youtube.com", "youtube-nocookie.com", "google.com")
        return googleFlow && host in GOOGLE_AUTH_HOSTS
    }

    companion object {
        const val EXTRA_URL = "com.getrix.orin.LOGIN_URL"
        const val EXTRA_COOKIES_PATH = "com.getrix.orin.LOGIN_COOKIES_PATH"
        private val GOOGLE_AUTH_HOSTS = setOf(
            "accounts.google.com", "www.google.com", "google.com",
            "www.youtube.com", "youtube.com", "m.youtube.com",
            "music.youtube.com", "www.youtube-nocookie.com",
            "youtube-nocookie.com",
        )

        /** Last two labels, three for common second-level suffixes
         *  (co.uk, com.au, ...). Approximation, fail-closed enough
         *  for a login host lock. */
        internal fun registrableDomain(host: String): String {
            val labels = host.lowercase().trimEnd('.').split('.')
                .filter { it.isNotEmpty() }
            if (labels.size <= 2) return labels.joinToString(".")
            val secondLevel = setOf(
                "co", "com", "org", "net", "ac", "gov", "edu",
            )
            return if (labels[labels.size - 2] in secondLevel &&
                labels.last().length == 2
            ) {
                labels.takeLast(3).joinToString(".")
            } else {
                labels.takeLast(2).joinToString(".")
            }
        }
    }

}
