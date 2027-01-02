//! A running analog reception: rtl_tcp input on one thread, the engine on
//! another. The owner polls `snapshot()` for the state and the audio produced
//! since the previous call.
use crate::{
    engine::{Receiver, State, STEP},
    Mode,
};
use receiver_core::rtl_tcp::AutoGain;
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};

/// Queued audio beyond this is dropped (the player fell behind).
const MAX_AUDIO: usize = 30 * STEP;
/// Raw input backlog beyond this is skipped (processing fell behind).
const MAX_BACKLOG: usize = 50;

#[derive(Clone, Debug, Deserialize)]
pub struct Config {
    /// "tc", "c" or "yard".
    pub mode: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub ppm: i32,
    /// Manual tuner gain in dB; `None` steps down from the highest gain
    /// while the ADC clips (the tuner's own AGC overloads it).
    #[serde(default)]
    pub gain_db: Option<f64>,
}

impl Config {
    fn validate(&self) -> Result<(Mode, SocketAddr), String> {
        let mode = Mode::get(&self.mode).ok_or("受信モードが正しくありません")?;
        let ip: IpAddr = self
            .host
            .parse()
            .map_err(|_| "RTL-TCP: IPv4 / IPv6 アドレスを入力してください")?;
        if self.port == 0 {
            return Err("RTL-TCP: ポートを指定してください".into());
        }
        if !(-1000..=1000).contains(&self.ppm)
            || self
                .gain_db
                .is_some_and(|g| !g.is_finite() || !(-10.0..=100.0).contains(&g))
        {
            return Err(
                "RTL-TCP: ゲインは −10–100 dB、周波数補正は −1000–1000 ppm を指定してください"
                    .into(),
            );
        }
        Ok((mode, SocketAddr::new(ip, self.port)))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Overview {
    /// "connecting", "receiving", "stopped" or "failed".
    pub state: &'static str,
    pub running: bool,
    pub error: Option<String>,
    pub title: &'static str,
    /// Channel names and frequencies of the mode.
    pub waves: Vec<(String, u32)>,
    pub status: State,
    /// Seconds of input skipped because processing fell behind.
    pub skipped: f64,
    /// Automatic gain: (step, number of steps) in the tuner's gain table.
    pub gain_step: Option<(u32, u32)>,
}

struct Shared {
    state: &'static str,
    error: Option<String>,
    status: State,
    audio: Vec<f32>,
    skipped: usize,
    hold: usize,
    gain_step: Option<(u32, u32)>,
}

pub struct Session {
    mode: Mode,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
}

fn command(stream: &mut TcpStream, code: u8, value: u32) -> std::io::Result<()> {
    let mut message = [code; 5];
    message[1..].copy_from_slice(&value.to_be_bytes());
    stream.write_all(&message)
}

impl Session {
    pub fn start(config: Config) -> Result<Self, String> {
        let (mode, address) = config.validate()?;
        let shared = Arc::new(Mutex::new(Shared {
            state: "connecting",
            error: None,
            status: State {
                mode: mode.key,
                ..State::default()
            },
            audio: Vec::new(),
            skipped: 0,
            hold: 0,
            gain_step: None,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (blocks, incoming) = mpsc::sync_channel::<Vec<u8>>(MAX_BACKLOG);
        let reader = {
            let (shared, stop, mode) = (shared.clone(), stop.clone(), mode.clone());
            thread::Builder::new()
                .name("analog-input".into())
                .spawn(move || {
                    if let Err(e) = read(&mode, address, &config, &stop, &blocks, &shared) {
                        if !stop.load(Ordering::Acquire) {
                            let mut s = shared.lock().unwrap();
                            s.state = "failed";
                            s.error = Some(e);
                        }
                    }
                })
                .map_err(|e| e.to_string())?
        };
        let worker = {
            let (shared, mode) = (shared.clone(), mode.clone());
            thread::Builder::new()
                .name("analog".into())
                .spawn(move || {
                    let mut receiver = Receiver::new(mode);
                    while let Ok(raw) = incoming.recv() {
                        receiver.hold = shared.lock().unwrap().hold;
                        let out = receiver.run(&raw);
                        let status = receiver.state();
                        let mut s = shared.lock().unwrap();
                        s.status = status;
                        s.audio.extend(
                            out.play
                                .iter()
                                .map(|v| (v / 32768.0).clamp(-1.0, 1.0) as f32),
                        );
                        if s.audio.len() > MAX_AUDIO {
                            let excess = s.audio.len() - MAX_AUDIO;
                            s.audio.drain(..excess);
                        }
                    }
                })
                .map_err(|e| e.to_string())?
        };
        Ok(Self {
            mode,
            shared,
            stop,
            threads: vec![reader, worker],
        })
    }

    /// Current state and the 8 kHz audio produced since the last call.
    pub fn snapshot(&self) -> (Overview, Vec<f32>) {
        let mut s = self.shared.lock().unwrap();
        let audio = std::mem::take(&mut s.audio);
        let overview = Overview {
            state: s.state,
            running: matches!(s.state, "connecting" | "receiving"),
            error: s.error.clone(),
            title: self.mode.title,
            waves: self.mode.waves.clone(),
            status: s.status.clone(),
            skipped: s.skipped as f64 / 10.0,
            gain_step: s.gain_step,
        };
        (overview, audio)
    }

    /// Fix playback to one channel (index), or `None` to follow calls.
    pub fn hold(&self, channel: Option<usize>) {
        let count = self.mode.waves.len();
        self.shared.lock().unwrap().hold = channel.filter(|c| *c < count).map_or(0, |c| c + 1);
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        let mut s = self.shared.lock().unwrap();
        if s.state != "failed" {
            s.state = "stopped";
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read(
    mode: &Mode,
    address: SocketAddr,
    config: &Config,
    stop: &AtomicBool,
    blocks: &mpsc::SyncSender<Vec<u8>>,
    shared: &Mutex<Shared>,
) -> Result<(), String> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(3)).map_err(|e| {
        format!("受信機（{address}）につながりません: {e}。SDR Driver が起動しているか確認してください。")
    })?;
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .map_err(|e| e.to_string())?;
    let io = |e: std::io::Error| format!("受信機との通信に失敗しました: {e}");
    command(&mut stream, 0x02, mode.rate).map_err(io)?;
    command(&mut stream, 0x01, mode.center).map_err(io)?;
    command(&mut stream, 0x05, config.ppm as u32).map_err(io)?;
    let mut header = [0u8; 12];
    fill(&mut stream, &mut header, stop)?;
    if &header[..4] != b"RTL0" {
        return Err("rtl_tcp サーバーではありません".into());
    }
    let gain_count = u32::from_be_bytes(header[8..12].try_into().unwrap());
    // Manual gain: fixed. Empty: the digital receiver's automatic gain,
    // stepping down from the top of the tuner's table while the ADC clips.
    let mut auto = None;
    match config.gain_db {
        Some(gain) => {
            command(&mut stream, 0x03, 1).map_err(io)?;
            command(&mut stream, 0x04, (gain * 10.0).round() as i32 as u32).map_err(io)?;
        }
        None => match AutoGain::new(gain_count, mode.rate) {
            Some(gain) => {
                command(&mut stream, 0x03, 1).map_err(io)?;
                command(&mut stream, 0x0d, gain.index()).map_err(io)?;
                auto = Some(gain);
            }
            // No gain table reported: leave it to the tuner.
            None => command(&mut stream, 0x03, 0).map_err(io)?,
        },
    }
    {
        let mut s = shared.lock().unwrap();
        s.state = "receiving";
        s.gain_step = auto.as_ref().map(|g| (g.index() + 1, gain_count));
    }
    loop {
        let mut raw = vec![0u8; mode.block_bytes()];
        fill(&mut stream, &mut raw, stop)?;
        if let Some(index) = auto.as_mut().and_then(|g| g.observe(&raw)) {
            command(&mut stream, 0x0d, index).map_err(io)?;
            shared.lock().unwrap().gain_step = Some((index + 1, gain_count));
        }
        match blocks.try_send(raw) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => shared.lock().unwrap().skipped += 1,
            Err(mpsc::TrySendError::Disconnected(_)) => return Ok(()),
        }
    }
}

/// read_exact that gives up quietly when asked to stop, and reports a
/// receiver that stopped sending for 5 s.
fn fill(stream: &mut TcpStream, buffer: &mut [u8], stop: &AtomicBool) -> Result<(), String> {
    let mut done = 0;
    let mut waited = Duration::ZERO;
    while done < buffer.len() {
        if stop.load(Ordering::Acquire) {
            return Err("stopped".into());
        }
        match stream.read(&mut buffer[done..]) {
            Ok(0) => return Err("受信機との接続が切れました".into()),
            Ok(n) => {
                done += n;
                waited = Duration::ZERO;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                waited += Duration::from_millis(200);
                if waited >= Duration::from_secs(5) {
                    return Err("受信機から電波が届きません".into());
                }
            }
            Err(e) => return Err(format!("受信機との通信に失敗しました: {e}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A fake rtl_tcp server that records the commands and streams a recording.
    fn serve(data: Vec<u8>) -> (u16, thread::JoinHandle<Vec<[u8; 5]>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.write_all(b"RTL0\0\0\0\x05\0\0\0\x1d").unwrap();
            let _ = socket.write_all(&data);
            socket
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            let mut commands = Vec::new();
            let mut c = [0u8; 5];
            while socket.read_exact(&mut c).is_ok() {
                commands.push(c);
            }
            commands
        });
        (port, handle)
    }

    #[test]
    fn tunes_the_mode_and_reports_a_transmission() {
        // 2 s of a 1990 Hz tone, FM-modulated onto the TC channel (+50 kHz).
        let mode = Mode::get("tc").unwrap();
        let rate = f64::from(mode.rate);
        let mut phase = 0.0f64;
        let data: Vec<u8> = (0..mode.rate as usize * 2)
            .flat_map(|n| {
                let t = n as f64 / rate;
                phase += std::f64::consts::TAU
                    * (50_000.0 + 3000.0 * (std::f64::consts::TAU * 1990.0 * t).sin())
                    / rate;
                [127.5 + 60.0 * phase.cos(), 127.5 + 60.0 * phase.sin()].map(|v| v.round() as u8)
            })
            .collect();
        let (port, server) = serve(data);
        let mut session = Session::start(Config {
            mode: "tc".into(),
            host: "127.0.0.1".into(),
            port,
            ppm: 3,
            gain_db: None,
        })
        .unwrap();
        let mut heard = Vec::new();
        for _ in 0..60 {
            thread::sleep(Duration::from_millis(50));
            let (overview, audio) = session.snapshot();
            heard.extend(audio);
            if overview.status.ago.is_some() {
                break;
            }
        }
        let (overview, _) = session.snapshot();
        assert_eq!(overview.state, "receiving");
        assert_eq!(overview.gain_step, Some((29, 29)));
        assert!(
            overview.status.ago.is_some(),
            "the beeps count as a transmission"
        );
        assert!(heard.iter().any(|v| v.abs() > 0.1), "the tone is played");
        session.stop();
        assert_eq!(session.snapshot().0.state, "stopped");
        let commands = server.join().unwrap();
        assert_eq!(commands[0], [0x02, 0, 3, 0xa9, 0x80]); // 240000 S/s
        assert_eq!(commands[1][0], 0x01);
        assert_eq!(
            u32::from_be_bytes(commands[1][1..].try_into().unwrap()),
            399_750_000
        );
        assert_eq!(commands[2], [0x05, 0, 0, 0, 3]);
        // Automatic gain: manual mode at the top of the 29-step table.
        assert_eq!(commands[3], [0x03, 0, 0, 0, 1]);
        assert_eq!(commands[4], [0x0d, 0, 0, 0, 28]);
    }

    #[test]
    fn a_missing_server_fails_with_a_message() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let session = Session::start(Config {
            mode: "c".into(),
            host: "127.0.0.1".into(),
            port,
            ppm: 0,
            gain_db: None,
        })
        .unwrap();
        thread::sleep(Duration::from_millis(300));
        let (overview, _) = session.snapshot();
        assert_eq!(overview.state, "failed");
        assert!(!overview.running);
        assert!(overview.error.unwrap().contains("つながりません"));
    }

    #[test]
    fn rejects_unknown_modes() {
        let config = Config {
            mode: "x".into(),
            host: "127.0.0.1".into(),
            port: 1234,
            ppm: 0,
            gain_db: None,
        };
        assert!(Session::start(config).is_err());
    }
}

#[cfg(test)]
mod gain_tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn clipping_input_steps_the_gain_down() {
        let mode = Mode::get("tc").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.write_all(b"RTL0\0\0\0\x05\0\0\0\x1d").unwrap();
            // 3 s of hard clipping.
            let clipped: Vec<u8> = (0..mode.rate as usize * 3)
                .flat_map(|n| if n % 2 == 0 { [255, 0] } else { [0, 255] })
                .collect();
            let _ = socket.write_all(&clipped);
            socket
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            let mut commands = Vec::new();
            let mut c = [0u8; 5];
            while socket.read_exact(&mut c).is_ok() {
                commands.push(c);
            }
            commands
        });
        let mut session = Session::start(Config {
            mode: "tc".into(),
            host: "127.0.0.1".into(),
            port,
            ppm: 0,
            gain_db: None,
        })
        .unwrap();
        for _ in 0..80 {
            thread::sleep(Duration::from_millis(50));
            if session
                .snapshot()
                .0
                .gain_step
                .is_some_and(|(step, _)| step < 29)
            {
                break;
            }
        }
        let step = session.snapshot().0.gain_step.unwrap().0;
        session.stop();
        let commands = server.join().unwrap();
        assert!(step < 29, "the gain went down (now step {step})");
        let lowered: Vec<u32> = commands
            .iter()
            .filter(|c| c[0] == 0x0d)
            .map(|c| u32::from_be_bytes(c[1..].try_into().unwrap()))
            .collect();
        assert_eq!(lowered[0], 28);
        assert!(lowered.windows(2).all(|w| w[1] < w[0]), "{lowered:?}");
    }

    #[test]
    fn a_manual_gain_is_fixed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.write_all(b"RTL0\0\0\0\x05\0\0\0\x1d").unwrap();
            socket
                .set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            let mut commands = Vec::new();
            let mut c = [0u8; 5];
            while socket.read_exact(&mut c).is_ok() {
                commands.push(c);
            }
            commands
        });
        let mut session = Session::start(Config {
            mode: "c".into(),
            host: "127.0.0.1".into(),
            port,
            ppm: 0,
            gain_db: Some(32.8),
        })
        .unwrap();
        thread::sleep(Duration::from_millis(200));
        assert_eq!(session.snapshot().0.gain_step, None);
        session.stop();
        let commands = server.join().unwrap();
        assert_eq!(commands[3], [0x03, 0, 0, 0, 1]);
        assert_eq!(commands[4], [0x04, 0, 0, 1, 72]); // 328 = 32.8 dB
    }
}
