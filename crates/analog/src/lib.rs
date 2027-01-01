//! Analog FM train radio, ported from the Raspberry Pi receiver
//! (analog_engine.py and channelize.rs): TC alarm (TC列警), C type and the
//! yard/shunting channels (構内・入換). Input is raw u8 I/Q as rtl_tcp sends it,
//! 0.1 s at a time; output is 8 kHz audio and the state of every channel.
pub mod channelize;
pub mod dsp;
pub mod engine;
pub mod session;

/// One receiving mode: where to tune and which channels to listen to.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Mode {
    pub key: &'static str,
    pub title: &'static str,
    pub center: u32,
    pub rate: u32,
    /// Channel filter pass and stop edges (Hz).
    pub width: (f64, f64),
    /// Undo transmitter pre-emphasis.
    pub treble: bool,
    /// Seconds of silence before a call is over.
    pub hang: f64,
    /// Tell leaks of strong neighbours from real signals (yard channels).
    pub leaks: bool,
    pub waves: Vec<(String, u32)>,
}

impl Mode {
    /// Every mode, in menu order.
    pub fn all() -> Vec<Self> {
        ["tc", "c", "yard"]
            .iter()
            .filter_map(|k| Self::get(k))
            .collect()
    }

    pub fn get(key: &str) -> Option<Self> {
        let waves =
            |list: &[(&str, u32)]| list.iter().map(|(n, f)| ((*n).to_owned(), *f)).collect();
        Some(match key {
            "tc" => Self {
                key: "tc",
                title: "TC列警",
                center: 399_750_000,
                rate: 240_000,
                width: (6000.0, 7500.0),
                treble: true,
                hang: 0.3,
                leaks: false,
                waves: waves(&[("", 399_800_000)]),
            },
            "c" => Self {
                key: "c",
                title: "Cタイプ",
                center: 414_812_500,
                rate: 1_024_000,
                width: (6000.0, 7500.0),
                treble: true,
                hang: 2.0,
                leaks: false,
                waves: waves(&[
                    ("下り", 415_200_000),
                    ("上り", 414_550_000),
                    ("入換", 414_425_000),
                ]),
            },
            "yard" => Self {
                key: "yard",
                title: "構内入換",
                center: 365_243_750,
                rate: 240_000,
                width: (5000.0, 6250.0),
                treble: false,
                hang: 2.0,
                leaks: true,
                waves: (0..12)
                    .map(|i| (format!("CH{}", i + 1), 365_175_000 + 12_500 * i))
                    .collect(),
            },
            _ => return None,
        })
    }

    /// Bytes of raw u8 I/Q per 0.1 s block.
    pub fn block_bytes(&self) -> usize {
        self.rate as usize / 10 * 2
    }

    pub fn offsets(&self) -> Vec<i64> {
        self.waves
            .iter()
            .map(|(_, hz)| i64::from(*hz) - i64::from(self.center))
            .collect()
    }
}
