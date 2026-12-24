//! Android yt-dlp execution via Chaquopy (in-process CPython).
//! No yt-dlp binary can be exec'd on Android (W^X), so probe and
//! delegate download call Kotlin `YtDlpBridge.runJson` over JNI.
//! The JavaVM/context come from ndk-context (initialised by wry).

use crate::error::MediaError;
use crate::probe::JsRuntime;
use jni::objects::{JObject, JValue};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

/// Global yt-dlp run lock (audit §6.1). Chaquopy yt-dlp runs
/// in-process and mutates interpreter-global state (`sys.argv`,
/// redirected stdout/stderr), so concurrent runs corrupt each
/// other's argv/output. Every run — probe or download — serializes
/// on this lock (the Kotlin runner holds its own lock too, as
/// defence in depth for any non-Rust caller).
fn ytdlp_run_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Run yt-dlp with `args`; combined output is also appended to
/// `log_file` as it is produced ("" = no streaming log).
/// Blocking; call off the main thread. `timeout` bounds the wait —
/// on expiry the Python call keeps running detached (it cannot be
/// killed safely in-process) and Timeout is returned.
pub fn run_ytdlp(
    args: &[String],
    log_file: &str,
    timeout: Option<Duration>,
) -> Result<(i32, String), MediaError> {
    let args: Vec<String> = args.to_vec();
    let log_file = log_file.to_owned();
    // Set when the caller times out while this run is still queued
    // behind the global lock: the queued run then skips execution
    // entirely instead of doing stale work (e.g. probe fallback
    // attempts piling up behind a detached download). A run that
    // already started cannot be interrupted and finishes detached,
    // still holding the lock, so nothing runs concurrently with it.
    let abandoned = Arc::new(AtomicBool::new(false));
    let abandoned_thread = abandoned.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("getrix-ytdlp-chaquopy".into())
        .spawn(move || {
            let _guard = ytdlp_run_lock().lock().unwrap_or_else(|e| e.into_inner());
            if abandoned_thread.load(Ordering::SeqCst) {
                return;
            }
            let _ = tx.send(run_ytdlp_blocking(&args, &log_file));
        })
        .map_err(|e| MediaError::Spawn(e.to_string()))?;
    match timeout {
        Some(t) => rx.recv_timeout(t).map_err(|_| {
            abandoned.store(true, Ordering::SeqCst);
            MediaError::Timeout {
                seconds: t.as_secs(),
            }
        })?,
        None => rx
            .recv()
            .map_err(|_| MediaError::Spawn("yt-dlp bridge thread died".into()))?,
    }
}

fn run_ytdlp_blocking(args: &[String], log_file: &str) -> Result<(i32, String), MediaError> {
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| MediaError::Spawn(format!("JavaVM: {e}")))?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| MediaError::Spawn(format!("JNI attach: {e}")))?;
    let class = load_app_class(&mut env, "com.getrix.orin.YtDlpBridge")?;
    let string_class = env
        .find_class("java/lang/String")
        .map_err(|e| jni_err(&mut env, e))?;
    let empty = env.new_string("").map_err(|e| jni_err(&mut env, e))?;
    let array = env
        .new_object_array(args.len() as i32, &string_class, &empty)
        .map_err(|e| jni_err(&mut env, e))?;
    for (i, arg) in args.iter().enumerate() {
        let s = env.new_string(arg).map_err(|e| jni_err(&mut env, e))?;
        env.set_object_array_element(&array, i as i32, &s)
            .map_err(|e| jni_err(&mut env, e))?;
    }
    let log = env.new_string(log_file).map_err(|e| jni_err(&mut env, e))?;
    let result = env
        .call_static_method(
            &class,
            "runJson",
            "([Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[
                JValue::Object(&JObject::from(array)),
                JValue::Object(&JObject::from(log)),
            ],
        )
        .map_err(|e| jni_err(&mut env, e))?;
    let obj = result.l().map_err(|e| jni_err(&mut env, e))?;
    let jstr: jni::objects::JString = obj.into();
    let text: String = env
        .get_string(&jstr)
        .map_err(|e| jni_err(&mut env, e))?
        .into();
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| MediaError::Spawn(format!("yt-dlp bridge reply: {e}")))?;
    Ok((
        v.get("code").and_then(|c| c.as_i64()).unwrap_or(1) as i32,
        v.get("output")
            .and_then(|o| o.as_str())
            .unwrap_or_default()
            .to_owned(),
    ))
}

/// Load an app class via the Activity context's classloader.
/// FindClass on a native-attached thread uses the system loader
/// and cannot see app classes (ClassNotFoundException).
fn load_app_class<'a>(
    env: &mut jni::JNIEnv<'a>,
    dotted: &str,
) -> Result<jni::objects::JClass<'a>, MediaError> {
    let ctx = ndk_context::android_context();
    let context = unsafe { JObject::from_raw(ctx.context().cast()) };
    let loader = env
        .call_method(&context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])
        .map_err(|e| jni_err(env, e))?
        .l()
        .map_err(|e| jni_err(env, e))?;
    let name = env.new_string(dotted).map_err(|e| jni_err(env, e))?;
    let class = env
        .call_method(
            &loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&JObject::from(name))],
        )
        .map_err(|e| jni_err(env, e))?
        .l()
        .map_err(|e| jni_err(env, e))?;
    Ok(class.into())
}

fn jni_err(env: &mut jni::JNIEnv, e: jni::errors::Error) -> MediaError {
    let mut detail = String::new();
    if env.exception_check().unwrap_or(false) {
        if let Ok(exc) = env.exception_occurred() {
            let _ = env.exception_clear();
            if let Ok(s) = env.call_method(&exc, "toString", "()Ljava/lang/String;", &[]) {
                if let Ok(obj) = s.l() {
                    let jstr: jni::objects::JString = obj.into();
                    if let Ok(text) = env.get_string(&jstr).map(String::from) {
                        detail = format!(": {text}");
                    }
                }
            }
        } else {
            let _ = env.exception_clear();
        }
    }
    MediaError::Spawn(format!("yt-dlp JNI bridge: {e}{detail}"))
}

/// The app's nativeLibraryDir — where extracted `jniLibs/*.so`
/// files live as real, executable files (extractNativeLibs=true).
/// `None` if the JNI lookup fails.
pub fn native_lib_dir() -> Option<PathBuf> {
    with_env(|env, ctx| {
        let info = env
            .call_method(
                ctx,
                "getApplicationInfo",
                "()Landroid/content/pm/ApplicationInfo;",
                &[],
            )
            .ok()?
            .l()
            .ok()?;
        let dir = env
            .get_field(&info, "nativeLibraryDir", "Ljava/lang/String;")
            .ok()?
            .l()
            .ok()?;
        let jstr: jni::objects::JString = dir.into();
        env.get_string(&jstr)
            .ok()
            .map(|s| PathBuf::from(String::from(s)))
    })
}

/// Bundled QuickJS runtime for yt-dlp's JS challenges, when present:
/// `libqjs.so` in nativeLibraryDir (full flavor jniLibs only).
/// Play flavor ships no qjs and YouTube is hard-rejected there, so
/// this is `None` in play-safe builds even if a stray file existed.
/// yt-dlp execs it as `libqjs.so --script <tempfile>` (subprocess
/// from the Chaquopy Python), which nativeLibraryDir permits.
pub fn quickjs_runtime() -> Option<JsRuntime> {
    #[cfg(feature = "play-safe")]
    {
        None
    }
    #[cfg(not(feature = "play-safe"))]
    {
        let path = native_lib_dir()?.join("libqjs.so");
        path.is_file().then_some(JsRuntime::QuickJs(path))
    }
}

/// Bundled LGPL ffmpeg for yt-dlp `--ffmpeg-location`:
/// `libffmpeg.so` in nativeLibraryDir (main jniLibs, both flavors;
/// arm64 only — x86_64 emulator builds resolve to `None` and keep
/// the honest no-ffmpeg downgrade). yt-dlp derives the ffprobe
/// companion name `libffprobe.so` from this filename.
pub fn ffmpeg_location() -> Option<PathBuf> {
    crate::ffmpeg::bundled_ffmpeg_in(&native_lib_dir()?)
}

/// Drain queued share/deep-link intents from Kotlin GetrixBridge.
/// Returns links (http/magnet/getrix/file path to copied .torrent).
pub fn drain_incoming_links() -> Vec<String> {
    let ctx = ndk_context::android_context();
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }) else {
        return Vec::new();
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return Vec::new();
    };
    let Ok(class) = load_app_class(&mut env, "com.getrix.orin.GetrixBridge") else {
        return Vec::new();
    };
    let Ok(result) = env.call_static_method(&class, "drainLinksJson", "()Ljava/lang/String;", &[])
    else {
        let _ = env.exception_clear();
        return Vec::new();
    };
    let Ok(obj) = result.l() else {
        return Vec::new();
    };
    let jstr: jni::objects::JString = obj.into();
    let Ok(text) = env.get_string(&jstr) else {
        return Vec::new();
    };
    let text: String = text.into();
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

fn with_env<T>(f: impl FnOnce(&mut jni::JNIEnv, &JObject) -> Option<T>) -> Option<T> {
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let context = unsafe { JObject::from_raw(ctx.context().cast()) };
    let out = f(&mut env, &context);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    out
}

fn jstr<'a>(env: &mut jni::JNIEnv<'a>, s: &str) -> Option<JObject<'a>> {
    env.new_string(s).ok().map(JObject::from)
}

/// Start/update the foreground-service progress notification.
pub fn fgs_update(title: &str, percent: i32, paused: bool, detail: &str) {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let (t, d) = (jstr(env, title)?, jstr(env, detail)?);
        env.call_static_method(
            &class,
            "updateDownloadService",
            "(Landroid/content/Context;Ljava/lang/String;IZLjava/lang/String;)V",
            &[
                JValue::Object(ctx),
                JValue::Object(&t),
                JValue::Int(percent),
                JValue::Bool(paused as u8),
                JValue::Object(&d),
            ],
        )
        .ok()?;
        Some(())
    });
}

pub fn fgs_stop() {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        env.call_static_method(
            &class,
            "stopDownloadService",
            "(Landroid/content/Context;)V",
            &[JValue::Object(ctx)],
        )
        .ok()?;
        Some(())
    });
}

pub fn notify_complete(title: &str, path: &str) {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let (t, p) = (jstr(env, title)?, jstr(env, path)?);
        env.call_static_method(
            &class,
            "notifyComplete",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)V",
            &[JValue::Object(ctx), JValue::Object(&t), JValue::Object(&p)],
        )
        .ok()?;
        Some(())
    });
}

pub fn notify_failed(title: &str, download_id: &str) {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let (t, id) = (jstr(env, title)?, jstr(env, download_id)?);
        env.call_static_method(
            &class,
            "notifyFailed",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)V",
            &[JValue::Object(ctx), JValue::Object(&t), JValue::Object(&id)],
        )
        .ok()?;
        Some(())
    });
}

/// Drain queued notification actions: Vec<(action, download_id)>.
pub fn drain_actions() -> Vec<(String, String)> {
    let text = with_env(|env, _ctx| {
        let class = load_app_class(env, "com.getrix.orin.GetrixBridge").ok()?;
        let result = env
            .call_static_method(&class, "drainActionsJson", "()Ljava/lang/String;", &[])
            .ok()?;
        let obj = result.l().ok()?;
        let jstr: jni::objects::JString = obj.into();
        env.get_string(&jstr).ok().map(String::from)
    })
    .unwrap_or_default();
    let Ok(v) = serde_json::from_str::<Vec<serde_json::Value>>(&text) else {
        return Vec::new();
    };
    v.iter()
        .filter_map(|o| {
            Some((
                o.get("action")?.as_str()?.to_owned(),
                o.get("id")
                    .and_then(|i| i.as_str())
                    .unwrap_or("")
                    .to_owned(),
            ))
        })
        .collect()
}

/// {metered, wifi, connected, batteryOptimized, notifications}
pub fn system_status() -> serde_json::Value {
    let text = with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let result = env
            .call_static_method(
                &class,
                "systemStatusJson",
                "(Landroid/content/Context;)Ljava/lang/String;",
                &[JValue::Object(ctx)],
            )
            .ok()?;
        let obj = result.l().ok()?;
        let jstr: jni::objects::JString = obj.into();
        env.get_string(&jstr).ok().map(String::from)
    })
    .unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({}))
}

/// Open a finished file in the system player/viewer (offline-safe).
pub fn open_file_path(path: &str) -> bool {
    let path = path.to_owned();
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let jpath = jstr(env, &path)?;
        let result = env
            .call_static_method(
                &class,
                "openFile",
                "(Landroid/content/Context;Ljava/lang/String;)Z",
                &[JValue::Object(ctx), JValue::Object(&jpath)],
            )
            .ok()?;
        result.z().ok()
    })
    .unwrap_or(false)
}

/// Native clipboard text for the Add sheet Paste button.
/// `navigator.clipboard.readText()` is denied in the Android
/// WebView, so Paste did nothing on the phone; this reads via
/// ClipboardManager while Getrix is foreground. "" = empty.
pub fn clipboard_text() -> String {
    call_string_method("com.getrix.orin.AndroidSystem", "clipboardText", &[])
}

/// Native clipboard write; false when the JNI call failed.
pub fn clipboard_set_text(text: &str) -> bool {
    let text = text.to_owned();
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let jtext = jstr(env, &text)?;
        let result = env
            .call_static_method(
                &class,
                "clipboardSetText",
                "(Landroid/content/Context;Ljava/lang/String;)Z",
                &[JValue::Object(ctx), JValue::Object(&jtext)],
            )
            .ok()?;
        result.z().ok()
    })
    .unwrap_or(false)
}

/// Open system per-app notification settings (permission recovery
/// after a hard denial of POST_NOTIFICATIONS).
pub fn open_notification_settings() {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        env.call_static_method(
            &class,
            "openNotificationSettings",
            "(Landroid/content/Context;)V",
            &[JValue::Object(ctx)],
        )
        .ok()?;
        Some(())
    });
}

pub fn open_battery_settings() {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        env.call_static_method(
            &class,
            "openBatterySettings",
            "(Landroid/content/Context;)V",
            &[JValue::Object(ctx)],
        )
        .ok()?;
        Some(())
    });
}

/// Call a Kotlin @JvmStatic (Context, String...) -> String method on an
/// app class; "" on any JNI failure (exception cleared by with_env).
fn call_string_method(class: &str, method: &str, args: &[&str]) -> String {
    let class = class.to_owned();
    let method = method.to_owned();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    with_env(|env, ctx| {
        let class = load_app_class(env, &class).ok()?;
        let mut jargs: Vec<JValue> = vec![JValue::Object(ctx)];
        let mut owned: Vec<JObject> = Vec::new();
        for arg in &args {
            owned.push(jstr(env, arg)?);
        }
        for obj in &owned {
            jargs.push(JValue::Object(obj));
        }
        let sig = format!(
            "(Landroid/content/Context;{})Ljava/lang/String;",
            "Ljava/lang/String;".repeat(args.len())
        );
        let result = env.call_static_method(&class, &method, &sig, &jargs).ok()?;
        let obj = result.l().ok()?;
        let jstr: jni::objects::JString = obj.into();
        env.get_string(&jstr).ok().map(String::from)
    })
    .unwrap_or_default()
}

/// Storage destination status for Settings:
/// {available, mode:"saf"|"mediastore", name, uri, writable,
///  defaultLabel:"Downloads/Getrix", lastError}
pub fn storage_status() -> serde_json::Value {
    let text = call_string_method("com.getrix.orin.StorageFolder", "statusJson", &[]);
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}

/// Launch the SAF folder picker (ACTION_OPEN_DOCUMENT_TREE). The pick
/// is persisted Kotlin-side (takePersistableUriPermission); Settings
/// re-reads storage_status() when the app regains focus. False when no
/// activity is alive to host the picker.
pub fn pick_storage_folder() -> bool {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.StorageFolder").ok()?;
        let result = env
            .call_static_method(
                &class,
                "pickFolder",
                "(Landroid/content/Context;)Z",
                &[JValue::Object(ctx)],
            )
            .ok()?;
        result.z().ok()
    })
    .unwrap_or(false)
}

/// Forget the picked SAF folder (releases the persisted permission);
/// completed downloads go back to MediaStore Downloads/Getrix.
pub fn clear_storage_folder() -> serde_json::Value {
    let text = call_string_method("com.getrix.orin.StorageFolder", "clearFolder", &[]);
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}

/// yt-dlp self-update status for Settings > Media tools:
/// {available, selfUpdateAllowed, pinned, activeVersion,
///  bundledVersion, previousVersion, autoUpdate, updating,
///  lastCheckAt, lastError}. Play flavor reports pinned=true and the
/// Kotlin side never touches the network there.
pub fn ytdlp_update_status() -> serde_json::Value {
    let text = call_string_method("com.getrix.orin.YtDlpBridge", "updateStatusJson", &[]);
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}

/// Manual yt-dlp check + install (Full flavor; checksum-verified,
/// previous copy kept for rollback). Blocking network + smoke test —
/// call off the UI/snapshot thread. Returns the status JSON.
pub fn ytdlp_update_now() -> serde_json::Value {
    let text = call_string_method("com.getrix.orin.YtDlpBridge", "updateNowJson", &[]);
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}

/// Roll yt-dlp back to the previous (or bundled pinned) copy.
/// Returns the status JSON.
pub fn ytdlp_rollback() -> serde_json::Value {
    let text = call_string_method("com.getrix.orin.YtDlpBridge", "rollbackJson", &[]);
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}

/// Enable/disable background yt-dlp auto-update (Full flavor only;
/// ignored when pinned). Returns the status JSON.
pub fn ytdlp_set_auto_update(enabled: bool) -> serde_json::Value {
    let text = call_string_method(
        "com.getrix.orin.YtDlpBridge",
        "setAutoUpdateJson",
        &[if enabled { "1" } else { "0" }],
    );
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}

/// GitHub release update status (AppUpdater.kt).
pub fn app_update_status() -> serde_json::Value {
    let text = call_string_method("com.getrix.orin.AppUpdater", "statusJsonBridge", &[]);
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}
/// Blocking GitHub release check; notifies once per new version.
pub fn app_update_check() -> serde_json::Value {
    let text = call_string_method("com.getrix.orin.AppUpdater", "checkNowJson", &[]);
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}
/// Full flavor: download latest APK asset + open system installer.
pub fn app_update_download() -> serde_json::Value {
    let text = call_string_method("com.getrix.orin.AppUpdater", "downloadJson", &[]);
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}
pub fn app_update_set_auto(enabled: bool) -> serde_json::Value {
    let text = call_string_method(
        "com.getrix.orin.AppUpdater",
        "setAutoJson",
        &[if enabled { "1" } else { "0" }],
    );
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"available": false}))
}

/// Copy one finished file to the picked SAF folder or MediaStore
/// Download/Getrix (video/audio collections, so gallery/music apps see
/// them). Blocking copy — call off the snapshot/UI thread. Returns
/// (ok, published content:// uri, destination label, error).
pub fn publish_completed(
    path: &str,
    relative_dir: &str,
) -> (bool, Option<String>, Option<String>, Option<String>) {
    let text = call_string_method(
        "com.getrix.orin.PublishDownload",
        "publishJson",
        &[path, relative_dir],
    );
    crate::publish_plan::parse_publish_result(&text)
}

/// Open the in-app sign-in WebView (Kotlin LoginActivity) for
/// `url`; exported cookies land at `cookies_path` (app-private).
/// Returns false when the JNI call could not be made.
pub fn login_open(url: &str, cookies_path: &str) -> bool {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.LoginCookies").ok()?;
        let (u, path) = (jstr(env, url)?, jstr(env, cookies_path)?);
        env.call_static_method(
            &class,
            "openLogin",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)V",
            &[
                JValue::Object(ctx),
                JValue::Object(&u),
                JValue::Object(&path),
            ],
        )
        .ok()?;
        Some(())
    })
    .is_some()
}

/// Logout: clear the WebView cookie store/storage (the exported
/// cookies file itself is deleted by the Rust caller).
pub fn login_clear_webview() {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.LoginCookies").ok()?;
        env.call_static_method(
            &class,
            "clearLogin",
            "(Landroid/content/Context;)V",
            &[JValue::Object(ctx)],
        )
        .ok()?;
        Some(())
    });
}

/// FGS update carrying the real thumbnail URL for the large icon.
pub fn fgs_update_thumb(title: &str, percent: i32, paused: bool, detail: &str, thumb: &str) {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let (t, d, th) = (jstr(env, title)?, jstr(env, detail)?, jstr(env, thumb)?);
        env.call_static_method(
            &class,
            "updateDownloadServiceThumb",
            "(Landroid/content/Context;Ljava/lang/String;IZLjava/lang/String;Ljava/lang/String;)V",
            &[
                JValue::Object(ctx),
                JValue::Object(&t),
                JValue::Int(percent),
                JValue::Bool(paused as u8),
                JValue::Object(&d),
                JValue::Object(&th),
            ],
        )
        .ok()?;
        Some(())
    });
}

/// Share sheet for a finished file (FileProvider/published URI).
pub fn share_file_path(path: &str) -> bool {
    let path = path.to_owned();
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let jpath = jstr(env, &path)?;
        let result = env
            .call_static_method(
                &class,
                "shareFile",
                "(Landroid/content/Context;Ljava/lang/String;)Z",
                &[JValue::Object(ctx), JValue::Object(&jpath)],
            )
            .ok()?;
        result.z().ok()
    })
    .unwrap_or(false)
}

/// Open the system Downloads folder (Downloads/Getrix lives there).
pub fn open_downloads_folder() -> bool {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.orin.AndroidSystem").ok()?;
        let result = env
            .call_static_method(
                &class,
                "openDownloadsFolder",
                "(Landroid/content/Context;)Z",
                &[JValue::Object(ctx)],
            )
            .ok()?;
        result.z().ok()
    })
    .unwrap_or(false)
}

/// Rename the published copy (MediaStore/SAF). JSON {ok,found,error}.
pub fn rename_published(old_name: &str, new_name: &str, size: u64) -> String {
    let size = size.to_string();
    call_string_method(
        "com.getrix.orin.AndroidSystem",
        "renamePublishedJson",
        &[old_name, new_name, &size],
    )
}

/// Delete the published copy (MediaStore/SAF). JSON {ok,found,error}.
pub fn delete_published(name: &str, size: u64) -> String {
    let size = size.to_string();
    call_string_method(
        "com.getrix.orin.AndroidSystem",
        "deletePublishedJson",
        &[name, &size],
    )
}

/// JPEG data-URI thumbnail (video frame/image), "" when none.
pub fn file_thumbnail(path: &str) -> String {
    call_string_method("com.getrix.orin.AndroidSystem", "fileThumbnail", &[path])
}
