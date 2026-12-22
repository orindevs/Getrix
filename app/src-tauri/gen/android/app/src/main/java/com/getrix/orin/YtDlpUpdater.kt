package com.getrix.orin

import android.content.Context
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.util.zip.ZipFile

/**
 * yt-dlp zipapp lifecycle for Android.
 *
 * Layout under filesDir/yt-dlp/ (private storage):
 *   yt-dlp.bundled.zip  copy of the APK/AAB asset (the pinned copy)
 *   yt-dlp.zip          active copy (Full flavor: may be an update)
 *   yt-dlp.prev.zip     previous active copy, kept for rollback
 *   state.json          versions + hashes + last check + last error
 *
 * Flavor policy is enforced by the caller (ChaquopyYtDlpRunner passes
 * selfUpdateAllowed from the flavor source set):
 *  - Play (selfUpdateAllowed=false): the bundled asset is always the
 *    active copy. No network call is ever made here, and an updated
 *    copy left behind by another flavor is ignored, never executed.
 *  - Full: a throttled background check (and a manual check from
 *    Settings) downloads the latest stable yt-dlp zipapp from the
 *    official GitHub release, verifies its SHA-256 against the
 *    publisher's SHA2-256SUMS *and* the GitHub API asset digest when
 *    present, validates the zip structure and that the embedded
 *    version matches the release tag, smoke-tests it with
 *    `--version`, and only then swaps it in — keeping the previous
 *    copy for one-tap rollback. Any failure leaves the active copy
 *    untouched and records lastError for Settings to show honestly.
 *
 * Downloads/verification happen outside the yt-dlp run lock; only the
 * final file swap takes it (the runner passes its lock via [commit]
 * callbacks), so an update never replaces the zip mid-run and a long
 * download never blocks a media probe.
 */
object YtDlpUpdater {
    private const val DIR = "yt-dlp"
    private const val BUNDLED = "yt-dlp.bundled.zip"
    private const val ACTIVE = "yt-dlp.zip"
    private const val PREVIOUS = "yt-dlp.prev.zip"
    private const val STAGING = "yt-dlp.staging.zip"
    private const val STATE = "state.json"
    private const val PREFS = "ytdlp-updater"
    private const val PREF_AUTO = "auto_update"

    /** Check on every app open; the per-process guard in
     *  maybeAutoUpdate prevents repeat checks within one session. */
    private const val CHECK_INTERVAL_MS = 0L
    private const val MAX_ZIPAPP_BYTES = 32L * 1024 * 1024
    private const val MAX_SUMS_BYTES = 64L * 1024
    private const val MAX_API_BYTES = 1024L * 1024
    private const val MAX_ZIP_ENTRIES = 20_000
    private const val MAX_UNCOMPRESSED = 128L * 1024 * 1024

    private const val LATEST_API =
        "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest"

    // Only the official release hosts may serve update bytes; redirects
    // to anything else (or to cleartext) abort the update.
    private val ALLOWED_HOSTS = setOf(
        "api.github.com",
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    )

    private val STATE_LOCK = Any()
    @Volatile private var autoStarted = false
    @Volatile private var updating = false
    // Hash of the active copy verified once per process; a mismatch on
    // later selection means on-disk corruption/tampering -> rollback.
    @Volatile private var verifiedActiveSha: String? = null

    private fun dir(context: Context): File =
        File(context.filesDir, DIR).apply { mkdirs() }

    // ---- state -----------------------------------------------------

    private data class State(
        var activeVersion: String? = null,
        var activeSha: String? = null,
        var previousVersion: String? = null,
        var previousSha: String? = null,
        var bundledVersion: String? = null,
        var bundledStamp: String? = null,
        var lastCheckAt: Long = 0,
        var lastError: String? = null,
    )

    private fun loadState(context: Context): State {
        val f = File(dir(context), STATE)
        if (!f.isFile) return State()
        return try {
            val o = JSONObject(f.readText())
            State(
                activeVersion = o.optString("activeVersion").ifEmpty { null },
                activeSha = o.optString("activeSha").ifEmpty { null },
                previousVersion = o.optString("previousVersion").ifEmpty { null },
                previousSha = o.optString("previousSha").ifEmpty { null },
                bundledVersion = o.optString("bundledVersion").ifEmpty { null },
                bundledStamp = o.optString("bundledStamp").ifEmpty { null },
                lastCheckAt = o.optLong("lastCheckAt", 0),
                lastError = if (o.isNull("lastError")) null else o.optString("lastError").ifEmpty { null },
            )
        } catch (_: Exception) {
            State()
        }
    }

    private fun saveState(context: Context, s: State) {
        val o = JSONObject()
            .put("activeVersion", s.activeVersion ?: JSONObject.NULL)
            .put("activeSha", s.activeSha ?: JSONObject.NULL)
            .put("previousVersion", s.previousVersion ?: JSONObject.NULL)
            .put("previousSha", s.previousSha ?: JSONObject.NULL)
            .put("bundledVersion", s.bundledVersion ?: JSONObject.NULL)
            .put("bundledStamp", s.bundledStamp ?: JSONObject.NULL)
            .put("lastCheckAt", s.lastCheckAt)
            .put("lastError", s.lastError ?: JSONObject.NULL)
        val target = File(dir(context), STATE)
        val tmp = File(dir(context), "$STATE.tmp")
        tmp.writeText(o.toString())
        if (!tmp.renameTo(target)) {
            tmp.copyTo(target, overwrite = true)
            tmp.delete()
        }
    }

    fun autoUpdateEnabled(context: Context): Boolean =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .getBoolean(PREF_AUTO, true)

    fun setAutoUpdateEnabled(context: Context, enabled: Boolean) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit().putBoolean(PREF_AUTO, enabled).apply()
    }

    // ---- bundled / active selection --------------------------------

    /** Stamp identifying the installed APK build; when it changes the
     *  bundled asset may have changed too, so re-extract it. */
    private fun buildStamp(context: Context): String = try {
        val info = context.packageManager.getPackageInfo(context.packageName, 0)
        // longVersionCode is API 28+; minSdk is 24.
        @Suppress("DEPRECATION")
        val code = if (android.os.Build.VERSION.SDK_INT >= 28) {
            info.longVersionCode
        } else {
            info.versionCode.toLong()
        }
        "$code:${info.lastUpdateTime}"
    } catch (_: Exception) {
        "unknown"
    }

    /** Ensure the bundled asset copy exists and is current. Caller
     *  holds the run lock. Returns the bundled file. */
    private fun ensureBundled(context: Context, state: State): File {
        val bundled = File(dir(context), BUNDLED)
        val stamp = buildStamp(context)
        if (bundled.isFile && bundled.length() > 0 && state.bundledStamp == stamp) {
            return bundled
        }
        val tmp = File(dir(context), "$BUNDLED.tmp")
        context.assets.open("yt-dlp").use { input ->
            FileOutputStream(tmp).use { input.copyTo(it) }
        }
        if (!tmp.renameTo(bundled)) {
            tmp.copyTo(bundled, overwrite = true)
            tmp.delete()
        }
        state.bundledStamp = stamp
        state.bundledVersion = zipVersion(bundled)
        // A new app build ships a new pinned yt-dlp: if the active
        // copy is older than (or the same as) the bundled one, the
        // bundled copy wins — never run a stale update over a newer
        // pinned release. A strictly newer verified update stays.
        val active = File(dir(context), ACTIVE)
        val bundledV = state.bundledVersion
        val activeV = state.activeVersion
        if (active.isFile && bundledV != null &&
            (activeV == null || compareVersions(activeV, bundledV) <= 0)
        ) {
            active.delete()
            state.activeVersion = null
            state.activeSha = null
            verifiedActiveSha = null
        }
        saveState(context, state)
        return bundled
    }

    /**
     * The zipapp to execute. Play always gets the bundled pinned copy.
     * Full gets the verified active copy, falling back to previous,
     * then bundled, if the active copy is missing or its hash no
     * longer matches what was verified at install time.
     * Caller holds the run lock.
     */
    fun activeZipapp(context: Context, selfUpdateAllowed: Boolean): File =
        synchronized(STATE_LOCK) {
            val state = loadState(context)
            val bundled = ensureBundled(context, state)
            if (!selfUpdateAllowed) return@synchronized bundled

            val active = File(dir(context), ACTIVE)
            if (active.isFile && active.length() > 0) {
                val expected = state.activeSha
                val ok = expected == null || verifiedActiveSha == expected ||
                    sha256(active) == expected
                if (ok) {
                    if (expected != null) verifiedActiveSha = expected
                    return@synchronized active
                }
                // Corrupt/tampered active copy: roll back, don't run it.
                state.lastError =
                    "Active yt-dlp failed its integrity check; rolled back."
                if (restorePreviousLocked(context, state)) {
                    saveState(context, state)
                    return@synchronized File(dir(context), ACTIVE)
                }
                active.delete()
                state.activeVersion = null
                state.activeSha = null
                verifiedActiveSha = null
                saveState(context, state)
                return@synchronized bundled
            }
            bundled
        }

    /** Move previous -> active (hash-checked). Caller holds STATE_LOCK. */
    private fun restorePreviousLocked(context: Context, state: State): Boolean {
        val prev = File(dir(context), PREVIOUS)
        if (!prev.isFile || prev.length() == 0L) return false
        val expected = state.previousSha
        if (expected != null && sha256(prev) != expected) return false
        val active = File(dir(context), ACTIVE)
        val tmp = File(dir(context), "$ACTIVE.tmp")
        prev.copyTo(tmp, overwrite = true)
        if (!tmp.renameTo(active)) {
            tmp.copyTo(active, overwrite = true)
            tmp.delete()
        }
        state.activeVersion = state.previousVersion
        state.activeSha = state.previousSha
        verifiedActiveSha = state.activeSha
        return true
    }

    // ---- status ------------------------------------------------------

    fun statusJson(context: Context, selfUpdateAllowed: Boolean): String {
        val state = synchronized(STATE_LOCK) {
            val s = loadState(context)
            // Populate bundled version lazily without extracting when
            // the copy already exists.
            if (s.bundledVersion == null) {
                val bundled = File(dir(context), BUNDLED)
                if (bundled.isFile) s.bundledVersion = zipVersion(bundled)
            }
            s
        }
        val activeVersion = if (selfUpdateAllowed) {
            state.activeVersion ?: state.bundledVersion
        } else {
            state.bundledVersion
        }
        return JSONObject()
            .put("available", true)
            .put("selfUpdateAllowed", selfUpdateAllowed)
            .put("pinned", !selfUpdateAllowed)
            .put("activeVersion", activeVersion ?: JSONObject.NULL)
            .put("bundledVersion", state.bundledVersion ?: JSONObject.NULL)
            .put(
                "previousVersion",
                if (selfUpdateAllowed) state.previousVersion ?: JSONObject.NULL
                else JSONObject.NULL,
            )
            .put("autoUpdate", selfUpdateAllowed && autoUpdateEnabled(context))
            .put("updating", updating)
            .put("lastCheckAt", state.lastCheckAt)
            .put("lastError", state.lastError ?: JSONObject.NULL)
            .toString()
    }

    // ---- update ------------------------------------------------------

    class PreparedUpdate internal constructor(
        val version: String,
        val sha256: String,
        internal val staging: File,
    )

    sealed class CheckResult {
        data class UpToDate(val version: String?) : CheckResult()
        data class Ready(val prepared: PreparedUpdate) : CheckResult()
        data class Failed(val message: String) : CheckResult()
    }

    /**
     * Network phase: resolve the latest stable release, download and
     * fully verify the zipapp into staging. Does NOT touch the active
     * copy — call [commit] under the run lock to swap it in.
     * [smokeTest] runs the staged zipapp (e.g. `--version`) and must
     * return its version string or throw.
     */
    fun checkAndStage(
        context: Context,
        selfUpdateAllowed: Boolean,
        force: Boolean,
        smokeTest: (File) -> String,
    ): CheckResult {
        if (!selfUpdateAllowed) {
            return CheckResult.Failed(
                "yt-dlp is pinned in this build and updates with the app.",
            )
        }
        synchronized(STATE_LOCK) {
            val state = loadState(context)
            val due = System.currentTimeMillis() - state.lastCheckAt >= CHECK_INTERVAL_MS
            if (!force && !due) return CheckResult.UpToDate(state.activeVersion)
            if (updating) return CheckResult.Failed("An update check is already running.")
            updating = true
        }
        try {
            val release = JSONObject(
                String(fetch(LATEST_API, MAX_API_BYTES), Charsets.UTF_8),
            )
            val tag = release.optString("tag_name").trim()
            require(VERSION_RE.matches(tag)) { "Unexpected yt-dlp release tag: $tag" }
            var zipUrl: String? = null
            var sumsUrl: String? = null
            var apiDigest: String? = null
            val assets = release.optJSONArray("assets")
                ?: throw IllegalStateException("Release has no assets")
            for (i in 0 until assets.length()) {
                val asset = assets.optJSONObject(i) ?: continue
                when (asset.optString("name")) {
                    "yt-dlp" -> {
                        zipUrl = asset.optString("browser_download_url")
                        apiDigest = asset.optString("digest")
                            .removePrefix("sha256:").lowercase()
                            .takeIf { SHA_RE.matches(it) }
                    }
                    "SHA2-256SUMS" ->
                        sumsUrl = asset.optString("browser_download_url")
                }
            }
            val downloadUrl = zipUrl ?: throw IllegalStateException("No yt-dlp asset in release")
            val checksumUrl = sumsUrl
                ?: throw IllegalStateException("No SHA2-256SUMS in release")

            val current = synchronized(STATE_LOCK) {
                val s = loadState(context)
                s.lastCheckAt = System.currentTimeMillis()
                saveState(context, s)
                s.activeVersion ?: s.bundledVersion
            }
            if (current != null && compareVersions(tag, current) <= 0) {
                clearError(context)
                return CheckResult.UpToDate(current)
            }

            // Publisher checksum for the exact asset name.
            val sums = String(fetch(checksumUrl, MAX_SUMS_BYTES), Charsets.UTF_8)
            val expected = parseChecksum(sums, "yt-dlp")
                ?: throw IllegalStateException("No checksum for yt-dlp in SHA2-256SUMS")

            val bytes = fetch(downloadUrl, MAX_ZIPAPP_BYTES)
            val actual = sha256(bytes)
            require(actual == expected) {
                "yt-dlp checksum mismatch (expected $expected, got $actual)"
            }
            if (apiDigest != null) {
                require(actual == apiDigest) {
                    "yt-dlp checksum does not match the GitHub asset digest"
                }
            }

            val staging = File(dir(context), STAGING)
            FileOutputStream(staging).use { it.write(bytes) }
            try {
                validateZipapp(staging, tag)
                val smoked = smokeTest(staging).trim()
                require(smoked == tag) {
                    "Downloaded yt-dlp reports version $smoked, expected $tag"
                }
            } catch (t: Throwable) {
                staging.delete()
                throw t
            }
            return CheckResult.Ready(PreparedUpdate(tag, actual, staging))
        } catch (t: Throwable) {
            val message = t.message ?: t.javaClass.simpleName
            synchronized(STATE_LOCK) {
                val s = loadState(context)
                s.lastError = message
                saveState(context, s)
            }
            return CheckResult.Failed(message)
        } finally {
            updating = false
        }
    }

    /**
     * Swap a verified staging copy in as active, keeping the old
     * active copy as previous for rollback. Caller holds the run lock
     * (so no yt-dlp run can observe a half-swapped zip). Returns the
     * status JSON.
     */
    fun commit(
        context: Context,
        selfUpdateAllowed: Boolean,
        prepared: PreparedUpdate,
    ): String = synchronized(STATE_LOCK) {
        check(selfUpdateAllowed) { "Self-update is not allowed in this build" }
        val state = loadState(context)
        ensureBundled(context, state)
        val active = File(dir(context), ACTIVE)
        val previous = File(dir(context), PREVIOUS)
        // Preserve what is running now (or the bundled copy on first
        // update) as the rollback target.
        val outgoing = if (active.isFile && active.length() > 0) {
            active to (state.activeVersion to state.activeSha)
        } else {
            File(dir(context), BUNDLED) to (state.bundledVersion to null)
        }
        val prevTmp = File(dir(context), "$PREVIOUS.tmp")
        outgoing.first.copyTo(prevTmp, overwrite = true)
        if (!prevTmp.renameTo(previous)) {
            prevTmp.copyTo(previous, overwrite = true)
            prevTmp.delete()
        }
        state.previousVersion = outgoing.second.first
        state.previousSha = outgoing.second.second ?: sha256(previous)

        if (!prepared.staging.renameTo(active)) {
            prepared.staging.copyTo(active, overwrite = true)
            prepared.staging.delete()
        }
        state.activeVersion = prepared.version
        state.activeSha = prepared.sha256
        state.lastError = null
        state.lastCheckAt = System.currentTimeMillis()
        verifiedActiveSha = prepared.sha256
        saveState(context, state)
        statusJson(context, selfUpdateAllowed)
    }

    /**
     * Roll back to the previous copy (or the bundled pinned copy when
     * there is no previous). Caller holds the run lock. The copy being
     * rolled back from becomes the new previous, so rollback is
     * itself reversible. Returns status JSON.
     */
    fun rollback(context: Context, selfUpdateAllowed: Boolean): String =
        synchronized(STATE_LOCK) {
            val state = loadState(context)
            val bundled = ensureBundled(context, state)
            if (!selfUpdateAllowed) {
                return@synchronized statusJson(context, false)
            }
            val active = File(dir(context), ACTIVE)
            val previous = File(dir(context), PREVIOUS)
            val havePrevious = previous.isFile && previous.length() > 0 &&
                (state.previousSha == null || sha256(previous) == state.previousSha)
            val target = if (havePrevious) previous else bundled
            val targetVersion =
                if (havePrevious) state.previousVersion else state.bundledVersion
            val targetSha = if (havePrevious) state.previousSha else sha256(bundled)

            // Stage the target first: it may BE the previous file,
            // which the next step overwrites with the outgoing active.
            val activeTmp = File(dir(context), "$ACTIVE.tmp")
            target.copyTo(activeTmp, overwrite = true)
            // Current active becomes the new previous (reversible).
            if (active.isFile && active.length() > 0) {
                val prevTmp = File(dir(context), "$PREVIOUS.tmp")
                active.copyTo(prevTmp, overwrite = true)
                if (!prevTmp.renameTo(previous)) {
                    prevTmp.copyTo(previous, overwrite = true)
                    prevTmp.delete()
                }
                state.previousVersion = state.activeVersion
                state.previousSha = state.activeSha
            }
            if (!activeTmp.renameTo(active)) {
                activeTmp.copyTo(active, overwrite = true)
                activeTmp.delete()
            }
            state.activeVersion = targetVersion
            state.activeSha = targetSha
            state.lastError = null
            verifiedActiveSha = targetSha
            saveState(context, state)
            statusJson(context, true)
        }

    /**
     * Fire-and-forget background auto-update (Full flavor, user toggle
     * on, every app open). [runExclusive] must run the commit under the
     * yt-dlp run lock; [smokeTest] as in [checkAndStage].
     */
    fun maybeAutoUpdate(
        context: Context,
        selfUpdateAllowed: Boolean,
        smokeTest: (File) -> String,
        runExclusive: (() -> Unit) -> Unit,
    ) {
        if (!selfUpdateAllowed || autoStarted) return
        if (!autoUpdateEnabled(context)) return
        autoStarted = true
        val appContext = context.applicationContext
        Thread({
            try {
                when (val result = checkAndStage(appContext, true, force = false, smokeTest)) {
                    is CheckResult.Ready -> runExclusive {
                        commit(appContext, true, result.prepared)
                    }
                    else -> Unit // up to date or failed (lastError recorded)
                }
            } catch (_: Throwable) {
                // Background path: never crash the app over an update.
            }
        }, "getrix-ytdlp-update").apply { isDaemon = true }.start()
    }

    private fun clearError(context: Context) {
        synchronized(STATE_LOCK) {
            val s = loadState(context)
            if (s.lastError != null) {
                s.lastError = null
                saveState(context, s)
            }
        }
    }

    // ---- verification helpers ---------------------------------------

    private val VERSION_RE = Regex("""\d{4}\.\d{2}\.\d{2}(\.\d+)?""")
    private val SHA_RE = Regex("""[0-9a-f]{64}""")

    /** Date-based versions (2026.12.12) compare segment-wise. */
    internal fun compareVersions(a: String, b: String): Int {
        val pa = a.split('.').map { it.toIntOrNull() ?: 0 }
        val pb = b.split('.').map { it.toIntOrNull() ?: 0 }
        for (i in 0 until maxOf(pa.size, pb.size)) {
            val d = (pa.getOrElse(i) { 0 }).compareTo(pb.getOrElse(i) { 0 })
            if (d != 0) return d
        }
        return 0
    }

    internal fun parseChecksum(sums: String, asset: String): String? {
        for (line in sums.lineSequence()) {
            val parts = line.trim().split(Regex("""\s+"""), limit = 2)
            if (parts.size != 2) continue
            val name = parts[1].trim().removePrefix("*")
            if (name == asset && SHA_RE.matches(parts[0].lowercase())) {
                return parts[0].lowercase()
            }
        }
        return null
    }

    /** Embedded version from yt_dlp/version.py, or null. */
    internal fun zipVersion(zip: File): String? = try {
        ZipFile(zip).use { zf ->
            val entry = zf.getEntry("yt_dlp/version.py") ?: return null
            val text = zf.getInputStream(entry).bufferedReader().readText()
            Regex("""__version__\s*=\s*'([^']+)'""").find(text)?.groupValues?.get(1)
        }
    } catch (_: Exception) {
        null
    }

    private fun validateZipapp(zip: File, expectedVersion: String) {
        ZipFile(zip).use { zf ->
            val entries = zf.entries().toList()
            require(entries.size in 1..MAX_ZIP_ENTRIES) { "yt-dlp zip has too many entries" }
            var total = 0L
            for (entry in entries) {
                val name = entry.name
                require(!name.startsWith("/") && !name.split('/').contains("..")) {
                    "yt-dlp zip contains an unsafe path: $name"
                }
                if (entry.size > 0) total += entry.size
            }
            require(total <= MAX_UNCOMPRESSED) { "yt-dlp zip is unexpectedly large" }
            require(
                zf.getEntry("__main__.py") != null ||
                    zf.getEntry("yt_dlp/__main__.py") != null,
            ) { "yt-dlp zip is missing its __main__.py entry point" }
        }
        val embedded = zipVersion(zip)
        require(embedded == expectedVersion) {
            "yt-dlp zip version $embedded does not match release $expectedVersion"
        }
    }

    internal fun sha256(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes)
            .joinToString("") { "%02x".format(it) }

    private fun sha256(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { input ->
            val buffer = ByteArray(64 * 1024)
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                digest.update(buffer, 0, read)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    /** HTTPS GET with manual redirect handling: every hop must stay
     *  on an allowlisted host, body capped at [maxBytes]. */
    private fun fetch(url: String, maxBytes: Long): ByteArray {
        var current = url
        repeat(6) {
            val parsed = URL(current)
            require(parsed.protocol == "https") { "Refusing non-HTTPS update URL" }
            require(parsed.host.lowercase() in ALLOWED_HOSTS) {
                "Refusing update download from ${parsed.host}"
            }
            val conn = parsed.openConnection() as HttpURLConnection
            conn.instanceFollowRedirects = false
            conn.connectTimeout = 15_000
            conn.readTimeout = 30_000
            conn.setRequestProperty("User-Agent", "Getrix (yt-dlp updater)")
            conn.setRequestProperty("Accept", "application/vnd.github+json, */*")
            try {
                when (val code = conn.responseCode) {
                    in 300..399 -> {
                        val location = conn.getHeaderField("Location")
                            ?: throw IllegalStateException("Redirect without Location")
                        current = URL(parsed, location).toString()
                    }
                    200 -> {
                        val declared = conn.contentLengthLong
                        require(declared < 0 || declared <= maxBytes) {
                            "Update download is too large"
                        }
                        return conn.inputStream.use { input ->
                            val out = java.io.ByteArrayOutputStream()
                            val buffer = ByteArray(64 * 1024)
                            var total = 0L
                            while (true) {
                                val read = input.read(buffer)
                                if (read < 0) break
                                total += read
                                require(total <= maxBytes) {
                                    "Update download is too large"
                                }
                                out.write(buffer, 0, read)
                            }
                            out.toByteArray()
                        }
                    }
                    else -> throw IllegalStateException(
                        "Update download failed: HTTP $code",
                    )
                }
            } finally {
                conn.disconnect()
            }
        }
        throw IllegalStateException("Too many redirects downloading yt-dlp update")
    }
}
