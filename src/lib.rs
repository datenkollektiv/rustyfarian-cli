//! Library half of rustyfarian-cli: host-side logic shared with the bench commands.
//!
//! `bench_config` loads a consumer repo's `bench/` tree exactly like the Python bench client;
//! `paths` resolves `--repo` like Python's `Path.resolve()`. `list` uses both.
//! `wave` is the pure half of `wave check` (ADR-012): text in, findings out.

pub mod bench_config;
pub mod bench_remote;
pub mod paths;
pub mod wave;
