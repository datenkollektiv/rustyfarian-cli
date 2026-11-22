//! Contract tests for the bench config loader, ported by behaviour from the Python client's
//! `tests/test_config.py` (`find`, `render_prompt`, `defines`, `placeholders` and CLI tests excluded).
//! Assertions use the same message substrings as Python.

mod boards;
mod commands;
mod common;
mod fixtures;
mod format_spec;
mod live;
mod local;
mod patterns;
mod scenarios;
mod steps;
