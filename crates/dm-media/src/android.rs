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
            let _guard = ytdlp_run_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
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
    let class = load_app_class(&mut env, "com.getrix.app.YtDlpBridge")?;
    let string_class = env
        .find_class("java/lang/String")
        .map_err(|e| jni_err(&mut env, e))?;
    let empty = env
        .new_string("")
        .map_err(|e| jni_err(&mut env, e))?;
    let array = env
        .new_object_array(args.len() as i32, &string_class, &empty)
        .map_err(|e| jni_err(&mut env, e))?;
    for (i, arg) in args.iter().enumerate() {
        let s = env.new_string(arg).map_err(|e| jni_err(&mut env, e))?;
        env.set_object_array_element(&array, i as i32, &s)
            .map_err(|e| jni_err(&mut env, e))?;
    }
    let log = env
        .new_string(log_file)
        .map_err(|e| jni_err(&mut env, e))?;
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
            .call_method(ctx, "getApplicationInfo", "()Landroid/content/pm/ApplicationInfo;", &[])
            .ok()?
            .l()
            .ok()?;
        let dir = env
            .get_field(&info, "nativeLibraryDir", "Ljava/lang/String;")
            .ok()?
            .l()
            .ok()?;
        let jstr: jni::objects::JString = dir.into();
        env.get_string(&jstr).ok().map(|s| PathBuf::from(String::from(s)))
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
    let Ok(class) = load_app_class(&mut env, "com.getrix.app.GetrixBridge") else {
        return Vec::new();
    };
    let Ok(result) = env.call_static_method(&class, "drainLinksJson", "()Ljava/lang/String;", &[])
    else {
        let _ = env.exception_clear();
        return Vec::new();
    };
    let Ok(obj) = result.l() else { return Vec::new() };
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
        let class = load_app_class(env, "com.getrix.app.AndroidSystem").ok()?;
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
        let class = load_app_class(env, "com.getrix.app.AndroidSystem").ok()?;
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
        let class = load_app_class(env, "com.getrix.app.AndroidSystem").ok()?;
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
        let class = load_app_class(env, "com.getrix.app.AndroidSystem").ok()?;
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
        let class = load_app_class(env, "com.getrix.app.GetrixBridge").ok()?;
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
                o.get("id").and_then(|i| i.as_str()).unwrap_or("").to_owned(),
            ))
        })
        .collect()
}

/// {metered, wifi, connected, batteryOptimized, notifications}
pub fn system_status() -> serde_json::Value {
    let text = with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.app.AndroidSystem").ok()?;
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

pub fn open_battery_settings() {
    with_env(|env, ctx| {
        let class = load_app_class(env, "com.getrix.app.AndroidSystem").ok()?;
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
