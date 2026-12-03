//! The wave version gate, pure half (ADR-012, `rustyfarian-ci/conventions/wave.md`).
//!
//! Everything here takes text and returns findings; the process and file access live in the
//! binary (`wave_cmd.rs`). Finding texts, check IDs and layout are those of the Python prototype
//! `rustyfarian-ci/scripts/wave-check.py`, so a plain `diff` shows parity.

pub mod canary;
pub mod file;
pub mod lock;
pub mod manifest;
pub mod pins;
pub mod report;
pub mod req;

pub use file::{Wave, WaveError, Waves, load_waves};
pub use report::{Finding, Level, Report};
pub use req::Req;
