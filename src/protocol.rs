use serde::{Deserialize, Serialize};

pub const VERSION: u16 = 2;
pub const CLIP_LIMIT: usize = 1024 * 1024;
pub const INPUT_FRAME: usize = 4096;
pub const CLIP_FRAME: usize = CLIP_LIMIT * 6 + 4096;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub enum Held {
    Key(u16),
    Button(u8),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub enum Input {
    Transition(Held, bool),
    Motion(i32, i32),
    Scroll(i32, i32),
    Capture,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Revision(pub u64, pub [u8; 32]);

#[derive(Debug, Deserialize, Serialize)]
pub enum Frame {
    Hello {
        version: u16,
        name: String,
        clip: Option<[u8; 32]>,
        #[serde(default)]
        pairing_ready: bool,
    },
    Confirm,
    Saved,
    ClipToken([u8; 32]),
    Start {
        control: u64,
        fraction: f64,
    },
    Ready(u64),
    Stop(u64, Option<f64>),
    Ping(u64),
    Pong {
        challenge: u64,
        applied: u64,
    },
    Event {
        control: u64,
        sequence: u64,
        token: u64,
        event: Input,
    },
    Ack(u64),
    Fresh(u64),
    CaptureResult(u64, Result<String, String>),
    Clipboard(Revision, Option<String>),
}

pub fn nonce<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("system randomness");
    bytes
}
