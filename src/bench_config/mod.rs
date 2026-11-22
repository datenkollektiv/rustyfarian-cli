//! Load a consumer repo's bench definition: `bench/bench.toml` plus `bench/<board>/*.toml`.
//!
//! A port of `load()` in `rustyfarian-bench` (`config.py`): the same files, the same
//! validation in the same order, the same messages. `bench/bench.local.toml` (optional,
//! git-ignored) overrides a few per-machine board values: `mac`, `usb_id`, `usb_serial`, `baud`.
//!
//! A board's optional `checks` list runs those checks first, in that order; the rest follow by
//! name. Boards keep the document order of `bench.toml`; only the scenario loop sorts by key.
//!
//! Known gaps against Python, none reachable by a consumer today: the regex engine is
//! `fancy-regex` (its error text and some `re` flags differ), TOML 1.1 syntax is accepted
//! where `tomllib` (1.0) rejects it, and integers are `i64`. Two looser-than-Python cases are
//! accepted: global flags in mid-pattern (`a(?i)b`) and variable-width lookbehind (`(?<=a+)b`).

mod board;
mod format;
mod pattern;
mod scenario;
mod step;
mod value;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use self::board::{local_overrides, parse_board};
use self::format::command;
pub(crate) use self::value::py_repr;

/// A command's argv with its placeholders filled: `part.format(**values)` for every part.
/// `where_` names the command in an error, as the loader does.
pub fn render_command(
    argv: &[String],
    where_: &str,
    values: &[(&str, &str)],
) -> Result<Vec<String>, ConfigError> {
    argv.iter()
        .map(|part| self::format::render(part, where_, values))
        .collect()
}
use self::value::table;

/// The bench definition is missing or malformed; the text names the file, the key and the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(String);

impl ConfigError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The full message, e.g. `bench/s3/c.toml step 1: unknown keys ['expcet']`.
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// How the board is reset when a port is opened: RTS (native USB), DTR (auto-reset bridges) or
/// not at all. `None` sends no reset pulse but opens like an ESP (DTR briefly high).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Rts,
    Dtr,
    None,
}

impl ResetMode {
    /// The lowercase word of `bench.toml` (`reset = "rts"`), as the `serve` API takes it.
    pub fn as_str(self) -> &'static str {
        match self {
            ResetMode::Rts => "rts",
            ResetMode::Dtr => "dtr",
            ResetMode::None => "none",
        }
    }
}

/// Placeholders a probe command or a prompt may use besides the names earlier steps captured.
pub const PROBE_FIELDS: [&str; 5] = ["port", "example", "board", "chip", "mac"];

/// Placeholders a scenario's `setup` may use: it runs before the board is detected.
pub const SETUP_FIELDS: [&str; 2] = ["example", "board"];

/// Board keys `bench/bench.local.toml` may set: values that differ between machines.
pub const LOCAL_BOARD_KEYS: [&str; 4] = ["baud", "mac", "usb_id", "usb_serial"];

pub(crate) fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    pub key: String,
    pub chip: String,
    pub name: String,
    pub mac: Option<String>,
    pub checks: Vec<String>,
    /// Per-board commands override `[commands]`; empty means use the global one.
    pub build: Vec<String>,
    pub flash: Vec<String>,
    /// Writes a merged flash image, for `submit`; `{example}` and `{image}`.
    pub image: Vec<String>,
    /// `false` for boards espflash cannot identify (e.g. AVR): the port is taken as given.
    pub detect: bool,
    pub baud: u64,
    pub reset: ResetMode,
    /// USB identity of an undetected board, `vid:pid` in lowercase hex, plus a serial number.
    pub usb_id: Option<String>,
    pub usb_serial: Option<String>,
    /// File that supplied `mac` when it was not bench.toml; for messages only.
    pub mac_source: Option<String>,
    /// The `mac` and `baud` from bench.toml, never local ones: what `submit` sends.
    pub committed_mac: Option<String>,
    pub committed_baud: u64,
}

/// One guided step; see the Python `Step` docstring for the meaning of each field.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub say: String,
    pub expect: Vec<String>,
    pub reject: Option<String>,
    pub timeout: f64,
    pub duration: Option<f64>,
    pub settle: f64,
    pub confirm: Option<String>,
    pub optional: bool,
    pub arm: bool,
    pub attended: bool,
    pub reset: bool,
    pub probe: Vec<String>,
    pub run: Vec<String>,
    pub run_timeout: f64,
    pub serial_reject: Option<String>,
}

impl Step {
    /// The step needs a person: a `confirm`, or `attended`.
    pub fn needs_person(&self) -> bool {
        self.confirm.is_some() || self.attended
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scenario {
    pub name: String,
    pub board: Board,
    pub examples: Vec<String>,
    pub steps: Vec<Step>,
    pub path: PathBuf,
    /// Host commands around each example; `hook_timeout` bounds every one of them.
    pub setup: Vec<Vec<String>>,
    pub teardown: Vec<Vec<String>>,
    pub hook_timeout: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BenchConfig {
    pub root: PathBuf,
    pub build: Vec<String>,
    pub flash: Vec<String>,
    /// In `bench.toml` document order; a local override replaces a board in place.
    pub boards: IndexMap<String, Board>,
    pub scenarios: Vec<Scenario>,
    pub image: Vec<String>,
}

impl BenchConfig {
    pub fn board_dir(&self, board: &Board) -> PathBuf {
        self.root.join(&board.key)
    }

    pub fn build_for<'a>(&'a self, board: &'a Board) -> &'a [String] {
        if board.build.is_empty() {
            &self.build
        } else {
            &board.build
        }
    }

    pub fn flash_for<'a>(&'a self, board: &'a Board) -> &'a [String] {
        if board.flash.is_empty() {
            &self.flash
        } else {
            &board.flash
        }
    }

    pub fn image_for<'a>(&'a self, board: &'a Board) -> &'a [String] {
        if board.image.is_empty() {
            &self.image
        } else {
            &board.image
        }
    }
}

/// `_read_toml`: IO, UTF-8 and syntax errors all become `"{path}: {error}"`.
pub(crate) fn read_toml(path: &Path) -> Result<toml::Table, ConfigError> {
    let wrap = |e: &dyn fmt::Display| ConfigError::new(format!("{}: {e}", path.display()));
    let bytes = std::fs::read(path).map_err(|e| wrap(&e))?;
    let text = String::from_utf8(bytes).map_err(|e| wrap(&e))?;
    if text.starts_with('\u{feff}') {
        // tomllib rejects a BOM; so do we
        return Err(wrap(
            &"invalid statement (UTF-8 BOM at the start of the file)",
        ));
    }
    // Python's read_text uses universal newlines: \r\n and a lone \r become \n
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.parse::<toml::Table>().map_err(|e| wrap(&e))
}

/// Drop `.` components so `Path::new(".")` joins like Python's `Path(".")`; an empty result stays empty so messages read `bench/...`.
pub(crate) fn normalize_repo(repo: &Path) -> PathBuf {
    let cleaned: PathBuf = repo
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    cleaned
}

/// Scenario files of one board: every entry whose name ends in `.toml` (dotfiles and
/// directories included, as Python's `glob` yields them), keyed by file stem. A missing or
/// unreadable directory is empty.
fn scenario_paths(dir: &Path) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_name().to_string_lossy().ends_with(".toml") {
            continue;
        }
        if let Some(stem) = path.file_stem() {
            found.insert(stem.to_string_lossy().into_owned(), path);
        }
    }
    found
}

/// Load `repo/bench`: commands, boards (merged with the local file) and every scenario.
pub fn load(repo: &Path) -> Result<BenchConfig, ConfigError> {
    let repo = normalize_repo(repo);
    let repo = repo.as_path();
    let root = repo.join("bench");
    let main = root.join("bench.toml");
    let shown = main.display().to_string();
    if !main.is_file() {
        return Err(ConfigError::new(format!("{shown} not found")));
    }
    let data = read_toml(&main)?;

    let commands = table(&data, "commands", &shown)?;
    let missing = |name: &str| ConfigError::new(format!("{shown}: missing commands.{name}"));
    let build = command(
        commands.get("build").ok_or_else(|| missing("build"))?,
        "commands.build",
        &set(&["example"]),
    )?;
    let flash = command(
        commands.get("flash").ok_or_else(|| missing("flash"))?,
        "commands.flash",
        &set(&["example", "port"]),
    )?;
    let image = match commands.get("image") {
        Some(v) => command(v, "commands.image", &set(&["example", "image"]))?,
        None => Vec::new(),
    };

    let committed = table(&data, "boards", &shown)?;
    // bench.toml must be valid on its own: other machines have no local file.
    let mut boards: IndexMap<String, Board> = IndexMap::new();
    for (key, raw) in &committed {
        let board = parse_board(key, raw, &format!("boards.{key}"), None, None)?;
        boards.insert(key.clone(), board);
    }
    let local_path = root.join("bench.local.toml");
    if local_path.is_file() {
        for (key, values) in local_overrides(&local_path, &committed)? {
            let mut merged = match committed.get(&key) {
                Some(toml::Value::Table(t)) => t.clone(),
                _ => toml::Table::new(),
            };
            let from_local = values.contains_key("mac");
            for (k, v) in values {
                merged.insert(k, v);
            }
            let board = parse_board(
                &key,
                &toml::Value::Table(merged),
                &format!("{}: boards.{key}", local_path.display()),
                from_local.then_some("bench.local.toml"),
                boards.get(&key),
            )?;
            boards.insert(key, board);
        }
    }

    let mut keys: Vec<&String> = boards.keys().collect();
    keys.sort();
    let mut scenarios = Vec::new();
    for key in keys {
        let board = &boards[key];
        let paths = scenario_paths(&root.join(key));
        let absent: Vec<&String> = board
            .checks
            .iter()
            .filter(|c| !paths.contains_key(*c))
            .collect();
        if !absent.is_empty() {
            return Err(ConfigError::new(format!(
                "{shown}: boards.{key}.checks names no scenario: {}",
                value::py_list_repr(&absent)
            )));
        }
        let rest = paths.keys().filter(|n| !board.checks.contains(n));
        let order: Vec<&String> = board.checks.iter().chain(rest).collect();
        for name in order {
            let path = &paths[name];
            let rel = path.strip_prefix(repo).unwrap_or(path);
            scenarios.push(scenario::load_scenario(
                path,
                &rel.display().to_string(),
                board,
            )?);
        }
    }

    Ok(BenchConfig {
        root,
        build,
        flash,
        boards,
        scenarios,
        image,
    })
}
