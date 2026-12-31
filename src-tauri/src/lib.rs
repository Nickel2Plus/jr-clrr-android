#[cfg(target_os = "android")]
mod aaudio;
#[cfg(target_os = "macos")]
mod icon;
mod native_audio;
mod preferences;
mod recording_directory;
mod speaker;

use native_audio::NativeAudio;
use receiver_core::{
    pipeline,
    session::{Config, Session},
    source,
};
use std::sync::{Arc, Mutex};
use tauri::Manager;
use tauri_plugin_receiver_service::ReceiverServiceExt;

/// Android plays audio from Rust so that reception continues in the
/// background; desktop keeps playing it in the WebView.
const NATIVE_AUDIO: bool = cfg!(target_os = "android");

#[derive(Default, Clone)]
struct Receiver(Arc<Mutex<Option<Session>>>);
#[derive(Default, Clone)]
struct PreferencesStore(Arc<preferences::Store>);
#[tauri::command]
async fn load_preferences(
    app: tauri::AppHandle,
    state: tauri::State<'_, PreferencesStore>,
) -> Result<Option<preferences::Preferences>, String> {
    let store = state.0.clone();
    let path = preferences::path(&app)?;
    tauri::async_runtime::spawn_blocking(move || store.load(&path))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn save_preferences(
    settings: preferences::Preferences,
    app: tauri::AppHandle,
    state: tauri::State<'_, PreferencesStore>,
) -> Result<(), String> {
    let store = state.0.clone();
    let path = preferences::path(&app)?;
    tauri::async_runtime::spawn_blocking(move || store.save(&path, &settings))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn devices() -> Result<Vec<source::Device>, String> {
    tauri::async_runtime::spawn_blocking(source::enumerate)
        .await
        .map_err(|e| e.to_string())?
}
/// "android" on the mobile build; the UI hides desktop-only inputs there.
#[tauri::command]
fn platform() -> &'static str {
    std::env::consts::OS
}
#[tauri::command]
fn presets(region: String) -> Result<Vec<pipeline::ChannelConfig>, String> {
    Ok(receiver_core::presets::resolve(&region)?.channels)
}
#[tauri::command]
async fn preset_catalog(
    path: Option<String>,
) -> Result<Vec<receiver_core::presets::ReceivePreset>, String> {
    tauri::async_runtime::spawn_blocking(move || match path {
        Some(path) => receiver_core::presets::load_file(std::path::Path::new(&path)),
        None => Ok(receiver_core::presets::catalog()?.to_vec()),
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn start(
    config: Config,
    app: tauri::AppHandle,
    state: tauri::State<'_, Receiver>,
    native: tauri::State<'_, NativeAudio>,
) -> Result<(), String> {
    let receiver = state.0.clone();
    let native = native.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        {
            let mut guard = receiver.lock().map_err(|e| e.to_string())?;
            if let Some(session) = guard.as_ref() {
                if session.snapshot(None).0.running {
                    return Err("受信中です。停止してから設定を変更してください。".into());
                }
            }
            native.clear();
            *guard = Some(Session::start(config)?);
            native.service_started();
        }
        // Reception still works in the foreground if the service fails.
        if let Err(e) = app.receiver_service().start() {
            eprintln!("{e}");
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn stop(
    app: tauri::AppHandle,
    state: tauri::State<'_, Receiver>,
) -> Result<receiver_core::recording::RecordingStatus, String> {
    let receiver = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let status = {
            let mut guard = receiver.lock().map_err(|e| e.to_string())?;
            match guard.as_mut() {
                Some(s) => {
                    s.stop();
                    s.stop_recording()
                }
                None => receiver_core::recording::RecordingStatus::default(),
            }
        };
        if let Err(e) = app.receiver_service().stop() {
            eprintln!("{e}");
        }
        Ok(status)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
fn default_recording_directory(app: tauri::AppHandle) -> Result<String, String> {
    recording_directory::default_directory(&app)?
        .into_os_string()
        .into_string()
        .map_err(|_| {
            "初期保存先の文字を読み取れませんでした。別の保存先フォルダーを選択してください。"
                .into()
        })
}
#[tauri::command]
async fn start_recording(
    directory: String,
    options: Option<receiver_core::recording::OutputOptions>,
    app: tauri::AppHandle,
    state: tauri::State<'_, Receiver>,
) -> Result<receiver_core::recording::RecordingStatus, String> {
    let receiver = state.0.clone();
    let default = recording_directory::default_directory(&app).ok();
    tauri::async_runtime::spawn_blocking(move || {
        let guard = receiver.lock().map_err(|e| e.to_string())?;
        let session = guard
            .as_ref()
            .ok_or("受信を開始してから録音してください。")?;
        let directory = std::path::Path::new(&directory);
        recording_directory::prepare(directory, default.as_deref())?;
        session.start_recording_with_options(directory, options.unwrap_or_default())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn stop_recording(
    state: tauri::State<'_, Receiver>,
) -> Result<receiver_core::recording::RecordingStatus, String> {
    let receiver = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let guard = receiver.lock().map_err(|e| e.to_string())?;
        Ok(guard
            .as_ref()
            .ok_or("録音中の受信セッションがありません。")?
            .stop_recording())
    })
    .await
    .map_err(|e| e.to_string())?
}
/// Whether the WebView should play audio itself.
#[tauri::command]
fn native_audio() -> bool {
    NATIVE_AUDIO
}
/// Listening switch and volume (0–100) for native playback.
#[tauri::command]
fn set_audio(listen: bool, volume: f32, native: tauri::State<'_, NativeAudio>) {
    native.set_audio(listen, volume / 100.0);
}
#[tauri::command]
fn snapshot(
    selected: Option<String>,
    automatic: Option<bool>,
    state: tauri::State<'_, Receiver>,
    native: tauri::State<'_, NativeAudio>,
) -> Result<serde_json::Value, String> {
    if NATIVE_AUDIO {
        // The audio thread owns the session's audio; return its overview.
        native.select(selected, automatic.unwrap_or(false));
        return Ok(match native.latest() {
            None => serde_json::Value::Null,
            Some(status) => {
                serde_json::json!({"status":status,"audio":[],"playing":native.playing()})
            }
        });
    }
    let guard = state.0.lock().map_err(|e| e.to_string())?;
    match guard.as_ref() {
        None => Ok(serde_json::Value::Null),
        Some(s) => {
            let (status, audio) =
                s.snapshot_with_monitor(selected.as_deref(), automatic.unwrap_or(false));
            Ok(serde_json::json!({"status":status,"audio":audio}))
        }
    }
}
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "macos")]
            icon::set_dock_icon()?;
            if NATIVE_AUDIO {
                let receiver = app.state::<Receiver>().0.clone();
                app.state::<NativeAudio>()
                    .spawn(app.handle().clone(), receiver);
            }
            Ok(())
        })
        .manage(Receiver::default())
        .manage(NativeAudio::default())
        .manage(PreferencesStore::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_receiver_service::init())
        .invoke_handler(tauri::generate_handler![
            devices,
            platform,
            load_preferences,
            save_preferences,
            presets,
            preset_catalog,
            start,
            stop,
            default_recording_directory,
            start_recording,
            stop_recording,
            native_audio,
            set_audio,
            snapshot
        ])
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                if let Some(mut session) = window.state::<Receiver>().0.lock().unwrap().take() {
                    session.stop();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("Unable to run receiver");
}
