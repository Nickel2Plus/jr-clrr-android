//! Run the analog receiver over a .cu8 recording (rtl_sdr u8 I/Q, no header).
//! Writes one JSON line per 0.1 s step and the played audio (f64 LE) next to
//! OUT, for comparison with the Python original (analog_engine.py).
//!     cargo run -p analog --release --example replay -- MODE IN.cu8 OUT
use analog::{engine::Receiver, Mode};
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = Mode::get(&args[1]).expect("mode: tc, c or yard");
    let raw = std::fs::read(&args[2]).unwrap();
    let mut receiver = Receiver::new(mode);
    let mut lines =
        std::io::BufWriter::new(std::fs::File::create(format!("{}.jsonl", args[3])).unwrap());
    let mut audio =
        std::io::BufWriter::new(std::fs::File::create(format!("{}.f64", args[3])).unwrap());
    let started = std::time::Instant::now();
    let steps = raw.len() / receiver.step_bytes();
    for block in raw.chunks_exact(receiver.step_bytes()) {
        let out = receiver.run(block);
        for v in &out.play {
            audio.write_all(&v.to_le_bytes()).unwrap();
        }
        let state = receiver.state();
        let tc = match receiver.trackers.first() {
            Some(analog::engine::Tracker::Approach(a)) => a.active,
            _ => false,
        };
        let chan: Vec<_> = out
            .sounds
            .iter()
            .zip(&out.analysis)
            .map(|(s, (share, pure, pitch))| {
                let rms = s
                    .as_ref()
                    .map(|s| (s.iter().map(|v| v * v).sum::<f64>() / s.len() as f64).sqrt());
                format!(
                    "[{},{},{},{}]",
                    rms.map_or("null".into(), |r| r.to_string()),
                    share,
                    pure,
                    pitch
                )
            })
            .collect();
        writeln!(
            lines,
            "{{\"now\":{:.1},\"selected\":{},\"active\":{:?},\"ago\":{},\"lost\":{},\"tc_active\":{},\"chan\":[{}]}}",
            receiver.now,
            state.selected.map_or("null".into(), |s| s.to_string()),
            state.active,
            state.ago.map_or("null".into(), |a| a.to_string()),
            state.lost,
            tc,
            chan.join(",")
        )
        .unwrap();
    }
    let seconds = started.elapsed().as_secs_f64();
    eprintln!(
        "{steps} steps ({:.1} s of radio) in {seconds:.2} s: {:.1}% of one core",
        steps as f64 / 10.0,
        seconds / (steps as f64 / 10.0) * 100.0
    );
}
