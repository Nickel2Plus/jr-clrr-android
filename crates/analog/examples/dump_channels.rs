//! Write the channelizer output of a .cu8 recording in the format the
//! Raspberry Pi's analog_engine.py reads from channelize: per 0.1 s the first
//! 8192 raw samples, then 1600 complex f32 LE samples per channel.
//! Used to compare the Rust engine with the Python original.
//!     cargo run -p analog --example dump_channels -- MODE IN.cu8 OUT.bin
use analog::{channelize::Channelizer, Mode};
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = Mode::get(&args[1]).expect("mode: tc, c or yard");
    let raw = std::fs::read(&args[2]).unwrap();
    let mut out = std::io::BufWriter::new(std::fs::File::create(&args[3]).unwrap());
    let mut channels = Channelizer::new(
        mode.rate as usize,
        &mode.offsets(),
        mode.width.0,
        mode.width.1,
    );
    for block in raw.chunks_exact(mode.block_bytes()) {
        out.write_all(&block[..8192 * 2]).unwrap();
        channels.run(block);
        for c in &channels.out {
            for (i, q) in c.i.iter().zip(&c.q) {
                out.write_all(&i.to_le_bytes()).unwrap();
                out.write_all(&q.to_le_bytes()).unwrap();
            }
        }
    }
}
