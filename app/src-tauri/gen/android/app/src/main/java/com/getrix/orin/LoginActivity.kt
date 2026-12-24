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
 * "Save & done", or automatically on exit once a Google/YouTube
 * auth cookie exists / a previous export is being refreshed.
 *
 * Google rejects sign-in from WebViews that identify as embedded
 * ("disallowed_useragent"), so the UA is the stock WebView UA with
 * the "; wv" marker removed — the same approach other yt-dlp
 * Android front-ends use. A challenge can still appear; the user
 * can retry or use another site login.
 */
class LoginActivity : Activity() {
    private lateinit var webView: WebView
    private var cookiesPath: String = ""
    private val visitedHosts = LinkedHashSet<String>()
    private var exported = false

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val startUrl = intent.getStringExtra(EXTRA_URL)
            ?.takeIf { it.startsWith("https://") || it.startsWith("http://") }
            ?: "https://www.youtube.com/"
        cookiesPath = intent.getStringExtra(EXTRA_COOKIES_PATH)
            ?.takeIf { it.isNotBlank() }
            ?: File(filesDir, "login-cookies/cookies.txt").absolutePath
        hostOf(startUrl)?.let { visitedHosts.add(it) }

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

        webView = WebView(this).apply {
            layoutParams = LinearLayout.LayoutParams(-1, 0, 1f)
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.databaseEnabled = true
            settings.cacheMode = WebSettings.LOAD_DEFAULT
            settings.userAgentString =
                settings.userAgentString.replace("; wv)", ")")
            webChromeClient = WebChromeClient()
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    view: WebView,
                    request: WebResourceRequest,
                ): Boolean {
                    val scheme = request.url.scheme?.lowercase()
                    // Only web navigation inside the login view;
                    // app deep links (intent:, market:, ...) are
                    // dropped instead of leaving the flow.
                    return scheme != "http" && scheme != "https"
                }

                override fun onPageFinished(view: WebView, url: String) {
                    hostOf(url)?.let { visitedHosts.add(it) }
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
        exported = count > 0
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
        // Refresh on exit when a sign-in clearly happened (auth
        // cookie present) or this session already exported, so
        // backing out after login still saves. Anonymous browsing
        // before login never creates a cookies file.
        if (!exported && cookiesPath.isNotBlank() &&
            (File(cookiesPath).isFile || LoginCookies.hasAuthCookie(visitedHosts))
        ) {
            exported = LoginCookies.export(this, cookiesPath, visitedHosts) > 0
        }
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

    companion object {
        const val EXTRA_URL = "com.getrix.orin.LOGIN_URL"
        const val EXTRA_COOKIES_PATH = "com.getrix.orin.LOGIN_COOKIES_PATH"
    }
}
