//! Helpers: a temp repo with a `bench/` tree, and the shared fixtures of the Python tests.

use std::fs;
use std::path::Path;

use rustyfarian_cli::bench_config::{BenchConfig, ConfigError, load};
use tempfile::TempDir;

pub const BENCH: &str = r#"
[commands]
build = ["just", "build-example", "{example}"]
flash = ["just", "flash", "{example}", "{port}"]

[boards.s3]
chip = "esp32s3"
name = "CrowPanel"
"#;

pub const B3F: &str = r#"
examples = ["hal_s3_b3f", "idf_s3_b3f"]

[[step]]
say = "banner"
expect = "ready"

[[step]]
say = "rotate"
duration = 5
reject = "pressed"
"#;

/// A temp repo; files are named relative to its `bench/` directory.
pub struct Repo {
    dir: TempDir,
}

impl Repo {
    pub fn new(files: &[(&str, &str)]) -> Repo {
        let repo = Repo {
            dir: tempfile::tempdir().expect("temp dir"),
        };
        for (name, text) in files {
            repo.put(name, text);
        }
        repo
    }

    pub fn put(&self, name: &str, text: &str) {
        self.put_bytes(name, text.as_bytes());
    }

    pub fn put_bytes(&self, name: &str, bytes: &[u8]) {
        let path = self.dir.path().join("bench").join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, bytes).expect("write");
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn load(&self) -> Result<BenchConfig, ConfigError> {
        load(self.path())
    }
}

/// A scenario with one step: `say = "s"` plus `lines`, with `examples = ["x"]`.
pub fn scenario(lines: &[&str]) -> String {
    scenario_with(lines, r#"["x"]"#)
}

pub fn scenario_with(lines: &[&str], examples: &str) -> String {
    format!(
        "examples = {examples}\n[[step]]\nsay = \"s\"\n{}\n",
        lines.join("\n")
    )
}

/// Load `bench/s3/c.toml` = `text` beside `bench`.
pub fn load_scenario_with(text: &str, bench: &str) -> Result<BenchConfig, ConfigError> {
    Repo::new(&[("bench.toml", bench), ("s3/c.toml", text)]).load()
}

pub fn load_scenario(text: &str) -> Result<BenchConfig, ConfigError> {
    load_scenario_with(text, BENCH)
}

pub fn ok(text: &str) -> BenchConfig {
    load_scenario(text).unwrap_or_else(|e| panic!("expected Ok, got: {e}"))
}

/// The error message of a scenario that must not load.
pub fn fails(text: &str) -> String {
    load_scenario(text)
        .expect_err("expected a ConfigError")
        .to_string()
}

pub fn fails_with(bench: &str, text: &str) -> String {
    load_scenario_with(text, bench)
        .expect_err("expected a ConfigError")
        .to_string()
}

/// Assert that `message` contains every one of `parts`.
#[track_caller]
pub fn has(message: &str, parts: &[&str]) {
    for part in parts {
        assert!(message.contains(part), "message {message:?} lacks {part:?}");
    }
}

/// A scenario file whose single step is `say = "..."` etc, for hook tests.
pub fn hooked(lines: &[&str]) -> String {
    format!(
        "examples = [\"x\"]\n{}\n[[step]]\nsay = \"s\"\nexpect = \"a\"\n",
        lines.join("\n")
    )
}
