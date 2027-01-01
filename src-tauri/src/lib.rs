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

/// The analog session (TC alarm, C type, yard). Only one of the two sessions
/// runs at a time: both use the same rtl_tcp server.
#[derive(Default)]
struct AnalogReceiver(Arc<Mutex<Option<analog::session::Session>>>);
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
    analog: tauri::State<'_, AnalogReceiver>,
    native: tauri::State<'_, NativeAudio>,
) -> Result<(), String> {
    let receiver = state.0.clone();
    let analog = analog.0.clone();
    let native = native.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        {
            let mut guard = receiver.lock().map_err(|e| e.to_string())?;
            if let Some(session) = guard.as_ref() {
                if session.snapshot(None).0.running {
                    return Err("受信中です。停止してから設定を変更してください。".into());
                }
            }
            if analog_running(&analog)? {
                return Err("アナログ受信中です。停止してから開始してください。".into());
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
fn analog_running(analog: &Mutex<Option<analog::session::Session>>) -> Result<bool, String> {
    let guard = analog.lock().map_err(|e| e.to_string())?;
    Ok(guard.as_ref().is_some_and(|s| s.snapshot().0.running))
}
#[tauri::command]
async fn analog_start(
    config: analog::session::Config,
    app: tauri::AppHandle,
    state: tauri::State<'_, Receiver>,
    analog: tauri::State<'_, AnalogReceiver>,
    native: tauri::State<'_, NativeAudio>,
) -> Result<(), String> {
    let receiver = state.0.clone();
    let analog = analog.0.clone();
    let native = native.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        {
            // Lock order: digital, then analog (as in the audio thread).
            let digital = receiver.lock().map_err(|e| e.to_string())?;
            if digital.as_ref().is_some_and(|s| s.snapshot(None).0.running) {
                return Err("デジタル受信中です。停止してから開始してください。".into());
            }
            let mut guard = analog.lock().map_err(|e| e.to_string())?;
            if guard.as_ref().is_some_and(|s| s.snapshot().0.running) {
                return Err("受信中です。停止してから開始してください。".into());
            }
            native.clear();
            // Drop (and so stop) a finished session before starting anew.
            *guard = None;
            *guard = Some(analog::session::Session::start(config)?);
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
async fn analog_stop(
    app: tauri::AppHandle,
    analog: tauri::State<'_, AnalogReceiver>,
) -> Result<(), String> {
    let analog = analog.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(session) = analog.lock().map_err(|e| e.to_string())?.as_mut() {
            session.stop();
        }
        if let Err(e) = app.receiver_service().stop() {
            eprintln!("{e}");
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
/// Analog modes with their channels, for the mode menu and channel list.
#[tauri::command]
fn analog_modes() -> Vec<analog::Mode> {
    analog::Mode::all()
}
/// Start SDR Driver's rtl_tcp server (Android) and wait until it is ready.
#[tauri::command]
async fn open_driver(arguments: String, app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || app.receiver_service().open_driver(&arguments))
        .await
        .map_err(|e| e.to_string())?
}
/// Fix playback to one channel (index into the mode's waves), or follow calls.
#[tauri::command]
fn analog_hold(
    channel: Option<usize>,
    analog: tauri::State<'_, AnalogReceiver>,
) -> Result<(), String> {
    if let Some(session) = analog.0.lock().map_err(|e| e.to_string())?.as_ref() {
        session.hold(channel);
    }
    Ok(())
}
#[tauri::command]
fn analog_snapshot(
    analog: tauri::State<'_, AnalogReceiver>,
    native: tauri::State<'_, NativeAudio>,
) -> Result<Option<analog::session::Overview>, String> {
    if NATIVE_AUDIO {
        return Ok(native.latest_analog());
    }
    let guard = analog.0.lock().map_err(|e| e.to_string())?;
    Ok(guard.as_ref().map(|s| s.snapshot().0))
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
                let analog = app.state::<AnalogReceiver>().0.clone();
                app.state::<NativeAudio>()
                    .spawn(app.handle().clone(), receiver, analog);
            }
            Ok(())
        })
        .manage(Receiver::default())
        .manage(AnalogReceiver::default())
        .manage(NativeAudio::default())
        .manage(PreferencesStore::default())
        .plugin(tauri_plugin_dialog::init())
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
            analog_modes,
            open_driver,
            analog_start,
            analog_stop,
            analog_hold,
            analog_snapshot,
            snapshot
        ])
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                if let Some(mut session) = window.state::<Receiver>().0.lock().unwrap().take() {
                    session.stop();
                }
                // Dropping the analog session stops it.
                drop(window.state::<AnalogReceiver>().0.lock().unwrap().take());
            }
        })
        .run(tauri::generate_context!())
        .expect("Unable to run receiver");
}
