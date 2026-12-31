//! AAudio output for Android. The device pulls samples from the shared
//! [`SpeakerBuffer`] in its own callback thread, so playback does not depend on
//! the WebView being awake. Media usage: the phone's volume buttons apply.
use crate::speaker::SpeakerBuffer;
use ndk::audio::{
    AudioCallbackResult, AudioDirection, AudioFormat, AudioSharingMode, AudioStream,
    AudioStreamBuilder,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

pub struct Output {
    stream: AudioStream,
    broken: Arc<AtomicBool>,
}

impl Output {
    pub fn open(buffer: Arc<Mutex<SpeakerBuffer>>) -> Result<Self, String> {
        let broken = Arc::new(AtomicBool::new(false));
        let flag = broken.clone();
        let stream = AudioStreamBuilder::new()
            .map_err(|e| e.to_string())?
            .direction(AudioDirection::Output)
            .format(AudioFormat::PCM_Float)
            .channel_count(1)
            .sharing_mode(AudioSharingMode::Shared)
            .data_callback(Box::new(move |stream, data, frames| {
                // SAFETY: AAudio hands us `frames` mono f32 samples to write.
                let out = unsafe {
                    std::slice::from_raw_parts_mut(data.cast::<f32>(), frames.max(0) as usize)
                };
                let rate = f64::from(stream.sample_rate());
                match buffer.lock() {
                    Ok(mut b) => b.fill(out, rate),
                    Err(_) => out.fill(0.0),
                }
                AudioCallbackResult::Continue
            }))
            // A route change (headphones unplugged, Bluetooth) disconnects the
            // stream. AAudio forbids closing it here; the owner reopens it.
            .error_callback(Box::new(move |_, _| flag.store(true, Ordering::Release)))
            .open_stream()
            .map_err(|e| format!("音声出力を開けません: {e}"))?;
        stream
            .request_start()
            .map_err(|e| format!("音声出力を開始できません: {e}"))?;
        Ok(Self { stream, broken })
    }

    pub fn broken(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.stream.request_stop();
    }
}
