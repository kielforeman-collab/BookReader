//! OS system media keys integration via `souvlaki` (desktop) and Android MediaSession JNI bridge.

use crate::models::AudioInterruptionSettings;
use crate::tts::TtsController;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig};
use std::path::Path;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::sync::Mutex;
#[cfg(target_os = "android")]
use std::sync::OnceLock;
use tauri::AppHandle;
#[cfg(target_os = "windows")]
use tauri::Manager;

/// Track title and optional local cover image path published to OS media controls.
pub struct MediaTrackMeta<'a> {
    pub title: &'a str,
    pub cover_path: Option<&'a Path>,
}

/// Formats a local cover image path into the exact `file://` URL format expected by `souvlaki`
/// on Windows (`file://C:\path\to\cover.jpg`) vs macOS/Linux (`file:///path/with%20spaces/cover.jpg`).
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
pub(crate) fn format_souvlaki_cover_url(path: &Path, is_windows: bool) -> Option<String> {
    let raw = path.to_str()?;
    if raw.trim().is_empty() {
        return None;
    }
    if is_windows {
        let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else {
            raw.strip_prefix(r"\\?\").unwrap_or(raw).to_string()
        };
        let normalized = stripped.replace('/', "\\");
        Some(format!("file://{normalized}"))
    } else {
        let slash_path = raw.replace('\\', "/");
        let abs = if slash_path.starts_with('/') {
            slash_path
        } else {
            format!("/{slash_path}")
        };
        let mut encoded = String::with_capacity(abs.len() + 16);
        for &b in abs.as_bytes() {
            if b == b'/' || b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                encoded.push(b as char);
            } else {
                encoded.push_str(&format!("%{b:02X}"));
            }
        }
        Some(format!("file://{encoded}"))
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub struct MediaKeysBridge {
    controls: Mutex<Option<MediaControls>>,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    covers_dir: PathBuf,
    had_cover: Mutex<bool>,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl MediaKeysBridge {
    pub fn init(app: &AppHandle, tts: Arc<TtsController>, covers_dir: PathBuf) -> Self {
        let controls = create_controls(app, tts);
        Self {
            controls: Mutex::new(controls),
            covers_dir,
            had_cover: Mutex::new(false),
        }
    }

    pub fn update_status(&self, meta: Option<MediaTrackMeta<'_>>, playing: bool, paused: bool) {
        let mut guard = self.controls.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ctrl) = guard.as_mut() else {
            return;
        };
        if let Some(m) = meta {
            let mut had_cover = self.had_cover.lock().unwrap_or_else(|e| e.into_inner());
            let effective_cover: Option<PathBuf> = if let Some(p) = m.cover_path
                && p.is_file()
            {
                *had_cover = true;
                Some(p.to_path_buf())
            } else {
                let was_set = *had_cover;
                *had_cover = false;
                if was_set {
                    windows_fallback_cover_path(&self.covers_dir)
                } else {
                    None
                }
            };

            let cover_url = effective_cover
                .as_deref()
                .and_then(|p| format_souvlaki_cover_url(p, cfg!(target_os = "windows")));
            let res = ctrl.set_metadata(MediaMetadata {
                title: Some(m.title),
                artist: Some("BookReader — Phonon 31M"),
                cover_url: cover_url.as_deref(),
                ..Default::default()
            });
            if res.is_err() && cover_url.is_some() {
                let _ = ctrl.set_metadata(MediaMetadata {
                    title: Some(m.title),
                    artist: Some("BookReader — Phonon 31M"),
                    ..Default::default()
                });
            }
        }
        let playback = if playing {
            MediaPlayback::Playing { progress: None }
        } else if paused {
            MediaPlayback::Paused { progress: None }
        } else {
            MediaPlayback::Stopped
        };
        let _ = ctrl.set_playback(playback);
    }
}

#[cfg(target_os = "windows")]
fn windows_fallback_cover_path(covers_dir: &Path) -> Option<PathBuf> {
    const DEFAULT_COVER_PNG: &[u8] = include_bytes!("../icons/128x128.png");
    let path = covers_dir.join("_bookreader_default_cover.png");
    if !path.is_file() {
        let _ = std::fs::create_dir_all(covers_dir);
        std::fs::write(&path, DEFAULT_COVER_PNG).ok()?;
    }
    Some(path)
}

#[cfg(all(not(target_os = "windows"), not(any(target_os = "android", target_os = "ios"))))]
fn windows_fallback_cover_path(_covers_dir: &Path) -> Option<PathBuf> {
    None
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn create_controls(#[allow(unused_variables)] app: &AppHandle, tts: Arc<TtsController>) -> Option<MediaControls> {
    #[cfg(target_os = "windows")]
    let hwnd = app
        .get_webview_window("main")
        .and_then(|w| w.hwnd().ok())
        .map(|h| h.0 as *mut std::ffi::c_void);

    #[cfg(not(target_os = "windows"))]
    let hwnd: Option<*mut std::ffi::c_void> = None;

    let config = PlatformConfig {
        dbus_name: "bookreader",
        display_name: "BookReader",
        hwnd,
    };

    let mut controls = match MediaControls::new(config) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = ?e, "Could not initialize OS media keys");
            return None;
        }
    };

    if let Err(e) = controls.attach(move |event: MediaControlEvent| match event {
        MediaControlEvent::Play => tts.resume(),
        MediaControlEvent::Pause | MediaControlEvent::Stop => tts.pause(),
        MediaControlEvent::Toggle => tts.toggle_play_pause(),
        MediaControlEvent::Next => tts.step_sentence(1),
        MediaControlEvent::Previous => tts.step_sentence(-1),
        _ => {}
    }) {
        tracing::warn!(error = ?e, "Could not attach media key handler");
        return None;
    }

    Some(controls)
}

#[cfg(target_os = "android")]
static ANDROID_TTS: OnceLock<Arc<TtsController>> = OnceLock::new();

#[cfg(target_os = "android")]
static ANDROID_LAST_TITLE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[cfg(target_os = "android")]
static ANDROID_LAST_COVER_PATH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(target_os = "android")]
static ANDROID_APP_FOREGROUND: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

#[cfg(target_os = "android")]
static ANDROID_RESUME_SYNC_NEEDED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "android")]
static ANDROID_POLICY_NOTIFICATIONS: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(0);

#[cfg(target_os = "android")]
static ANDROID_POLICY_TRANSIENT: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(0);

#[cfg(target_os = "android")]
static ANDROID_POLICY_OTHER_MEDIA: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(0);

#[cfg(target_os = "android")]
fn current_android_audio_focus_policy_codes() -> (i32, i32, i32) {
    (
        ANDROID_POLICY_NOTIFICATIONS.load(std::sync::atomic::Ordering::Acquire),
        ANDROID_POLICY_TRANSIENT.load(std::sync::atomic::Ordering::Acquire),
        ANDROID_POLICY_OTHER_MEDIA.load(std::sync::atomic::Ordering::Acquire),
    )
}

#[cfg(target_os = "ios")]
pub struct MediaKeysBridge;

#[cfg(target_os = "ios")]
impl MediaKeysBridge {
    pub fn init(_app: &AppHandle, _tts: Arc<TtsController>, _covers_dir: std::path::PathBuf) -> Self {
        Self
    }

    pub fn update_status(&self, _meta: Option<MediaTrackMeta<'_>>, _playing: bool, _paused: bool) {}
}

#[cfg(target_os = "android")]
pub struct MediaKeysBridge;

#[cfg(target_os = "android")]
impl MediaKeysBridge {
    pub fn init(_app: &AppHandle, tts: Arc<TtsController>, _covers_dir: std::path::PathBuf) -> Self {
        let _ = ANDROID_TTS.set(tts);
        Self
    }

    pub fn update_status(&self, meta: Option<MediaTrackMeta<'_>>, playing: bool, paused: bool) {
        let (resolved_title, resolved_cover) = {
            let mut title_guard = ANDROID_LAST_TITLE.lock().unwrap_or_else(|e| e.into_inner());
            let mut cover_guard = ANDROID_LAST_COVER_PATH
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(m) = meta {
                *title_guard = m.title.to_string();
                *cover_guard = m
                    .cover_path
                    .and_then(|p| p.to_str())
                    .map(str::to_string);
            }
            let title = if title_guard.is_empty() {
                "BookReader".to_string()
            } else {
                title_guard.clone()
            };
            (title, cover_guard.clone())
        };
        android_jni::notify_playback_state(
            &resolved_title,
            resolved_cover.as_deref(),
            playing,
            paused,
        );
    }
}

#[cfg(target_os = "android")]
mod android_jni {
    use super::ANDROID_TTS;
    use jni::JNIEnv;
    use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
    use jni::sys::jint;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    static JVM: OnceLock<jni::JavaVM> = OnceLock::new();
    static MAIN_ACTIVITY_CLASS: OnceLock<GlobalRef> = OnceLock::new();
    static PLAYBACK_SERVICE_CLASS: OnceLock<GlobalRef> = OnceLock::new();
    static MEDIA_ACTION_TX: OnceLock<std::sync::mpsc::SyncSender<jint>> = OnceLock::new();

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_bookreader_android_MainActivity_nativeBindApp(
        mut env: JNIEnv,
        class: JClass,
        _activity: JObject,
    ) {
        if let Ok(vm) = env.get_java_vm() {
            let _ = JVM.set(vm);
        }
        if let Ok(global_cls) = env.new_global_ref(class) {
            let _ = MAIN_ACTIVITY_CLASS.set(global_cls);
        }
        if PLAYBACK_SERVICE_CLASS.get().is_none() {
            match env.find_class("com/bookreader/android/BookReaderPlaybackService") {
                Ok(svc_cls) => {
                    if let Ok(global_svc) = env.new_global_ref(svc_cls) {
                        let _ = PLAYBACK_SERVICE_CLASS.set(global_svc);
                    }
                }
                Err(_) => {
                    let _ = env.exception_clear();
                }
            }
        }
        let (n, t, o) = super::current_android_audio_focus_policy_codes();
        push_audio_focus_policy_with_env(&mut env, n, t, o);
    }

    pub fn copy_content_uri_to_cache(uri: &str, dest_dir: &Path) -> Result<PathBuf, String> {
        let vm = JVM
            .get()
            .ok_or_else(|| "Android JVM not yet bound to MainActivity".to_string())?;
        let cls_ref = MAIN_ACTIVITY_CLASS
            .get()
            .ok_or_else(|| "Android MainActivity class reference not yet bound".to_string())?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|e| format!("Failed attaching JNI thread: {e}"))?;

        let local_cls_obj = env
            .new_local_ref(cls_ref.as_obj())
            .map_err(|e| format!("Failed creating MainActivity local ref: {e}"))?;
        let cls = JClass::from(local_cls_obj);

        let dest_str = dest_dir.to_string_lossy();
        let juri = env
            .new_string(uri)
            .map_err(|e| format!("Failed creating URI JNI string: {e}"))?;
        let jdest = env
            .new_string(dest_str.as_ref())
            .map_err(|e| format!("Failed creating dest JNI string: {e}"))?;
        let juri_obj = JObject::from(juri);
        let jdest_obj = JObject::from(jdest);

        let call_res = env.call_static_method(
            cls,
            "copyContentUriToCache",
            "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(&juri_obj), JValue::Object(&jdest_obj)],
        );

        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
            return Err("Android ContentResolver failed reading the selected file".to_string());
        }

        let val = call_res.map_err(|e| format!("JNI copyContentUriToCache failed: {e}"))?;
        let out_obj = val
            .l()
            .map_err(|e| format!("Unexpected JNI return type: {e}"))?;
        let out_jstr = JString::from(out_obj);
        let out_path: String = env
            .get_string(&out_jstr)
            .map_err(|e| format!("Failed reading cached file path: {e}"))?
            .into();
        Ok(PathBuf::from(out_path))
    }

    pub fn write_file_to_content_uri(src_path: &Path, uri: &str) -> Result<u64, String> {
        let vm = JVM
            .get()
            .ok_or_else(|| "Android JVM not yet bound to MainActivity".to_string())?;
        let cls_ref = MAIN_ACTIVITY_CLASS
            .get()
            .ok_or_else(|| "Android MainActivity class reference not yet bound".to_string())?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|e| format!("Failed attaching JNI thread: {e}"))?;

        let local_cls_obj = env
            .new_local_ref(cls_ref.as_obj())
            .map_err(|e| format!("Failed creating MainActivity local ref: {e}"))?;
        let cls = JClass::from(local_cls_obj);

        let src_str = src_path.to_string_lossy();
        let jsrc = env
            .new_string(src_str.as_ref())
            .map_err(|e| format!("Failed creating source JNI string: {e}"))?;
        let juri = env
            .new_string(uri)
            .map_err(|e| format!("Failed creating URI JNI string: {e}"))?;
        let jsrc_obj = JObject::from(jsrc);
        let juri_obj = JObject::from(juri);

        let call_res = env.call_static_method(
            cls,
            "writeFileToContentUri",
            "(Ljava/lang/String;Ljava/lang/String;)J",
            &[JValue::Object(&jsrc_obj), JValue::Object(&juri_obj)],
        );

        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
            return Err("Android ContentResolver failed writing to the selected destination".to_string());
        }

        let val = call_res.map_err(|e| format!("JNI writeFileToContentUri failed: {e}"))?;
        let bytes = val
            .j()
            .map_err(|e| format!("Unexpected JNI return type: {e}"))?;
        Ok(u64::try_from(bytes).unwrap_or(0))
    }

    pub fn open_external_url(url: &str) -> Result<(), String> {
        let vm = JVM
            .get()
            .ok_or_else(|| "Android JVM not yet bound to MainActivity".to_string())?;
        let cls_ref = MAIN_ACTIVITY_CLASS
            .get()
            .ok_or_else(|| "Android MainActivity class reference not yet bound".to_string())?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|e| format!("Failed attaching JNI thread: {e}"))?;

        let local_cls_obj = env
            .new_local_ref(cls_ref.as_obj())
            .map_err(|e| format!("Failed creating MainActivity local ref: {e}"))?;
        let cls = JClass::from(local_cls_obj);

        let jurl = env
            .new_string(url)
            .map_err(|e| format!("Failed creating URL JNI string: {e}"))?;
        let jurl_obj = JObject::from(jurl);

        let call_res = env.call_static_method(
            cls,
            "openExternalUrl",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jurl_obj)],
        );

        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
            return Err("Android failed opening external browser".to_string());
        }

        call_res.map_err(|e| format!("JNI openExternalUrl failed: {e}"))?;
        Ok(())
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_bookreader_android_BookReaderPlaybackService_nativeBindJvm(
        mut env: JNIEnv,
        class: JClass,
    ) {
        if let Ok(vm) = env.get_java_vm() {
            let _ = JVM.set(vm);
        }
        if let Ok(global_cls) = env.new_global_ref(class) {
            let _ = PLAYBACK_SERVICE_CLASS.set(global_cls);
        }
        let (n, t, o) = super::current_android_audio_focus_policy_codes();
        push_audio_focus_policy_with_env(&mut env, n, t, o);
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_bookreader_android_BookReaderPlaybackService_nativeSetAudioDucking(
        _env: JNIEnv,
        _class: JClass,
        ducked: jni::sys::jboolean,
    ) {
        if let Some(tts) = ANDROID_TTS.get() {
            tts.set_duck_gain(if ducked != 0 { 0.25 } else { 1.0 });
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_bookreader_android_MainActivity_nativeOnAppLifecycle(
        _env: JNIEnv,
        _class: JClass,
        foreground: jni::sys::jboolean,
    ) {
        let in_fg = foreground != 0;
        super::ANDROID_APP_FOREGROUND.store(in_fg, std::sync::atomic::Ordering::Release);
        if in_fg {
            super::ANDROID_RESUME_SYNC_NEEDED.store(true, std::sync::atomic::Ordering::Release);
        } else if let Some(tts) = ANDROID_TTS.get() {
            if !tts.is_actively_playing() {
                tts.suspend_audio_if_paused();
            }
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_bookreader_android_BookReaderPlaybackService_nativeOnMediaAction(
        _env: JNIEnv,
        _class: JClass,
        action: jint,
    ) {
        let tx = MEDIA_ACTION_TX.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<jint>(16);
            let _ = std::thread::Builder::new()
                .name("bookreader-media-action".to_string())
                .spawn(move || {
                    while let Ok(act) = rx.recv() {
                        let Some(tts) = ANDROID_TTS.get() else {
                            continue;
                        };
                        match act {
                            0 => tts.resume(),
                            1 => tts.pause(),
                            2 => tts.toggle_play_pause(),
                            3 => tts.step_sentence(1),
                            4 => tts.step_sentence(-1),
                            _ => {}
                        }
                        if matches!(act, 0 | 1 | 2) {
                            let evt = tts.current_state_event();
                            super::sync_android_playback_status(
                                matches!(evt.status.as_str(), "playing" | "loading"),
                                evt.status == "paused",
                            );
                        }
                    }
                });
            tx
        });
        let _ = tx.try_send(action);
    }

    fn playback_service_class<'local>(env: &mut JNIEnv<'local>) -> Option<JClass<'local>> {
        if let Some(cls_ref) = PLAYBACK_SERVICE_CLASS.get() {
            if let Ok(local) = env.new_local_ref(cls_ref.as_obj()) {
                return Some(JClass::from(local));
            }
        }
        match env.find_class("com/bookreader/android/BookReaderPlaybackService") {
            Ok(cls) => Some(cls),
            Err(_) => {
                let _ = env.exception_clear();
                None
            }
        }
    }

    pub fn notify_playback_state(title: &str, cover_path: Option<&str>, playing: bool, paused: bool) {
        let Some(vm) = JVM.get() else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        let Some(cls) = playback_service_class(&mut env) else {
            return;
        };
        let Ok(jtitle) = env.new_string(title) else {
            return;
        };
        let Ok(jcover) = env.new_string(cover_path.unwrap_or("")) else {
            return;
        };
        let _ = env.call_static_method(
            cls,
            "updatePlaybackStateFromNative",
            "(Ljava/lang/String;Ljava/lang/String;ZZ)V",
            &[
                JValue::Object(&JObject::from(jtitle)),
                JValue::Object(&JObject::from(jcover)),
                JValue::Bool(u8::from(playing)),
                JValue::Bool(u8::from(paused)),
            ],
        );
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }

    pub fn set_wake_lock(hold: bool) {
        let Some(vm) = JVM.get() else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        let Some(cls) = playback_service_class(&mut env) else {
            return;
        };
        let _ = env.call_static_method(
            cls,
            "setWakeLockFromNative",
            "(Z)V",
            &[JValue::Bool(u8::from(hold))],
        );
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }

    fn push_audio_focus_policy_with_env(
        env: &mut JNIEnv<'_>,
        notif: i32,
        transient_loss: i32,
        other_media: i32,
    ) {
        let Some(cls) = playback_service_class(env) else {
            return;
        };
        let _ = env.call_static_method(
            cls,
            "updateAudioFocusPolicyFromNative",
            "(III)V",
            &[
                JValue::Int(notif),
                JValue::Int(transient_loss),
                JValue::Int(other_media),
            ],
        );
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }

    pub fn notify_audio_focus_policy(notif: i32, transient_loss: i32, other_media: i32) {
        let Some(vm) = JVM.get() else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        push_audio_focus_policy_with_env(&mut env, notif, transient_loss, other_media);
    }
}

#[cfg(target_os = "android")]
pub fn sync_android_audio_focus_policy(policy: AudioInterruptionSettings) {
    let n = policy.notification_code();
    let t = policy.calls_and_alarms_code();
    let o = policy.other_media_code();
    ANDROID_POLICY_NOTIFICATIONS.store(n, std::sync::atomic::Ordering::Release);
    ANDROID_POLICY_TRANSIENT.store(t, std::sync::atomic::Ordering::Release);
    ANDROID_POLICY_OTHER_MEDIA.store(o, std::sync::atomic::Ordering::Release);
    android_jni::notify_audio_focus_policy(n, t, o);
}

#[cfg(not(target_os = "android"))]
pub fn sync_android_audio_focus_policy(_policy: AudioInterruptionSettings) {}

#[cfg(target_os = "android")]
pub fn sync_android_playback_status(playing: bool, paused: bool) {
    let (title, cover_path) = {
        let title_guard = ANDROID_LAST_TITLE.lock().unwrap_or_else(|e| e.into_inner());
        let cover_guard = ANDROID_LAST_COVER_PATH
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let title = if title_guard.is_empty() {
            "BookReader".to_string()
        } else {
            title_guard.clone()
        };
        (title, cover_guard.clone())
    };
    android_jni::notify_playback_state(&title, cover_path.as_deref(), playing, paused);
}

#[cfg(target_os = "android")]
pub fn set_android_wake_lock(hold: bool) {
    android_jni::set_wake_lock(hold);
}

#[cfg(target_os = "android")]
pub fn copy_android_content_uri(uri: &str, dest_dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    android_jni::copy_content_uri_to_cache(uri, dest_dir)
}

#[cfg(target_os = "android")]
pub fn write_file_to_android_content_uri(src_path: &Path, uri: &str) -> Result<u64, String> {
    android_jni::write_file_to_content_uri(src_path, uri)
}

#[cfg(target_os = "android")]
pub fn open_android_external_url(url: &str) -> Result<(), String> {
    android_jni::open_external_url(url)
}

#[cfg(target_os = "android")]
pub fn is_app_in_foreground() -> bool {
    ANDROID_APP_FOREGROUND.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(not(target_os = "android"))]
pub fn is_app_in_foreground() -> bool {
    true
}

#[cfg(target_os = "android")]
pub fn take_resume_sync_needed() -> bool {
    ANDROID_RESUME_SYNC_NEEDED.swap(false, std::sync::atomic::Ordering::AcqRel)
}

#[cfg(not(target_os = "android"))]
pub fn take_resume_sync_needed() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_souvlaki_cover_urls_for_windows_and_macos() {
        assert_eq!(format_souvlaki_cover_url(Path::new(""), true), None);
        assert_eq!(format_souvlaki_cover_url(Path::new("   "), false), None);

        // Windows SMTC strips `file://` and expects a native Windows path without percent-encoding or `\\?\`
        assert_eq!(
            format_souvlaki_cover_url(Path::new(r"\\?\C:\Users\Alice Smith\BookReader_Data\covers\book-1.png"), true),
            Some(r"file://C:\Users\Alice Smith\BookReader_Data\covers\book-1.png".to_string())
        );
        assert_eq!(
            format_souvlaki_cover_url(Path::new(r"\\?\UNC\server\share\covers\book-1.jpg"), true),
            Some(r"file://\\server\share\covers\book-1.jpg".to_string())
        );

        // macOS/Linux NSURL requires valid RFC 8089 `file:///...` with spaces and `#` percent-encoded
        assert_eq!(
            format_souvlaki_cover_url(
                Path::new("/Users/alice/Library/Application Support/Bookreader/BookReader_Data/covers/My Book #1.jpg"),
                false
            ),
            Some(
                "file:///Users/alice/Library/Application%20Support/Bookreader/BookReader_Data/covers/My%20Book%20%231.jpg"
                    .to_string()
            )
        );
    }
}
