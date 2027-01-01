//! Android: monitor the session from Rust instead of from the WebView.
//!
//! A background thread takes the session snapshot every 40 ms (digital or
//! analog, whichever runs), plays the selected channel through AAudio and
//! keeps the latest overview for the UI.
//! The WebView only reads that overview, so reception, automatic call
//! selection, playback and recording all continue while it is paused.
use crate::speaker::SpeakerBuffer;
use analog::session::{Overview as AnalogOverview, Session as AnalogSession};
use receiver_core::session::{Overview, Session};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri_plugin_receiver_service::ReceiverServiceExt;

const TICK: Duration = Duration::from_millis(40);
const REOPEN_DELAY: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Settings {
    selected: Option<String>,
    automatic: bool,
    listen: bool,
}

#[derive(Clone, Default)]
pub struct NativeAudio {
    settings: Arc<Mutex<Settings>>,
    latest: Arc<Mutex<Option<Overview>>>,
    latest_analog: Arc<Mutex<Option<AnalogOverview>>>,
    buffer: Arc<Mutex<SpeakerBuffer>>,
    service: Arc<AtomicBool>,
}

impl NativeAudio {
    /// What the UI asked to hear. Takes effect at the next tick.
    pub fn select(&self, selected: Option<String>, automatic: bool) {
        let mut s = self.settings.lock().unwrap();
        s.selected = selected;
        s.automatic = automatic;
    }

    pub fn set_audio(&self, listen: bool, volume: f32) {
        self.settings.lock().unwrap().listen = listen;
        self.buffer.lock().unwrap().set_gain(volume);
    }

    /// Latest overview, or `None` before the first tick of a new session.
    pub fn latest(&self) -> Option<Overview> {
        self.latest.lock().unwrap().clone()
    }

    /// Latest analog overview, or `None` before the first tick.
    pub fn latest_analog(&self) -> Option<AnalogOverview> {
        self.latest_analog.lock().unwrap().clone()
    }

    pub fn playing(&self) -> bool {
        self.buffer.lock().unwrap().playing()
    }

    /// Forget the previous session so the UI never sees its final state as
    /// the state of a session that is just starting.
    pub fn clear(&self) {
        *self.latest.lock().unwrap() = None;
        *self.latest_analog.lock().unwrap() = None;
        self.buffer.lock().unwrap().reset();
    }

    /// Call with the receiver lock held, right after storing a new session:
    /// the thread then ends the service once that session stops running.
    pub fn service_started(&self) {
        self.service.store(true, Ordering::Release);
    }

    pub fn spawn<R: tauri::Runtime>(
        &self,
        app: tauri::AppHandle<R>,
        receiver: Arc<Mutex<Option<Session>>>,
        analog: Arc<Mutex<Option<AnalogSession>>>,
    ) {
        let this = self.clone();
        thread::Builder::new()
            .name("speaker".into())
            .spawn(move || this.run(app, receiver, analog))
            .expect("Unable to start the audio thread");
    }

    fn run<R: tauri::Runtime>(
        self,
        app: tauri::AppHandle<R>,
        receiver: Arc<Mutex<Option<Session>>>,
        analog: Arc<Mutex<Option<AnalogSession>>>,
    ) {
        #[cfg(target_os = "android")]
        let mut output: Option<crate::aaudio::Output> = None;
        let mut retry = Instant::now();
        loop {
            thread::sleep(TICK);
            let (selected, automatic, listen) = {
                let s = self.settings.lock().unwrap();
                (s.selected.clone(), s.automatic, s.listen)
            };
            // Decide under the receiver locks (always digital, then analog),
            // so that a session started between the snapshot and this check
            // cannot lose its service.
            let (snapshot, analog_snapshot, running, end_service) =
                match (receiver.lock(), analog.lock()) {
                    (Ok(digital), Ok(analog)) => {
                        let snapshot = digital
                            .as_ref()
                            .map(|s| s.snapshot_with_monitor(selected.as_deref(), automatic));
                        let analog_snapshot = analog.as_ref().map(AnalogSession::snapshot);
                        let running = snapshot.as_ref().is_some_and(|(o, _)| o.running)
                            || analog_snapshot.as_ref().is_some_and(|(o, _)| o.running);
                        let end = !running && self.service.swap(false, Ordering::AcqRel);
                        (snapshot, analog_snapshot, running, end)
                    }
                    _ => (None, None, false, false),
                };
            {
                let mut buffer = self.buffer.lock().unwrap();
                match (&analog_snapshot, &snapshot) {
                    // Only one session runs at a time: the running one plays.
                    (Some((overview, audio)), _) if overview.running => {
                        if listen && overview.state == "receiving" {
                            buffer.push_samples(audio);
                        } else {
                            buffer.reset();
                        }
                    }
                    (_, Some((overview, audio))) if listen && overview.state == "receiving" => {
                        match &overview.selected_channel {
                            Some(channel) => buffer.push_frames(audio, channel),
                            None => buffer.reset(),
                        }
                    }
                    _ => buffer.reset(),
                }
            }
            *self.latest.lock().unwrap() = snapshot.map(|(overview, _)| overview);
            *self.latest_analog.lock().unwrap() = analog_snapshot.map(|(overview, _)| overview);

            // Hold the audio device only while something can be heard.
            #[cfg(target_os = "android")]
            {
                let wanted = running && listen;
                if output.as_ref().is_some_and(|o| o.broken()) {
                    output = None;
                    retry = Instant::now();
                }
                if !wanted {
                    output = None;
                } else if output.is_none() && Instant::now() >= retry {
                    match crate::aaudio::Output::open(self.buffer.clone()) {
                        Ok(o) => output = Some(o),
                        Err(e) => {
                            eprintln!("{e}");
                            retry = Instant::now() + REOPEN_DELAY;
                        }
                    }
                }
            }
            #[cfg(not(target_os = "android"))]
            let _ = (&mut retry, REOPEN_DELAY, running);

            // The service is started by the start command (Android allows
            // that only from the foreground); end it once reception ends.
            if end_service {
                if let Err(e) = app.receiver_service().stop() {
                    eprintln!("{e}");
                }
            }
        }
    }
}
