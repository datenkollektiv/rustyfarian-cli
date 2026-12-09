# ADR-012: The wave check is a version gate and lives in the CLI

## Status
Accepted; narrows the "Convention checking" non-goal of `VISION.md`

## Context
`rustyfarian-ci/conventions/wave.md` defines a wave: one immutable set of stack, family and tool versions every repo agrees on.
A Python prototype, `rustyfarian-ci/scripts/wave-check.py`, checks a repo against its wave (`check`, W01–W04 and W06–W11) and resolves the published family together (`canary`, W13).
Every Rust repo is to run the check in CI (`just ci-wave`) and at the release gate (`just wave --release`).
`VISION.md` lists convention checking as a non-goal: "Checking a repo against the family conventions stays with rustyfarian-ci and the family-resemblance skill."
The same vision says no consumer should need Python, and that family glue exists once, in this tool.

The wave check differs from the resemblance checks in three ways:
- It is a gate: CI and the release recipe branch on its exit code; the skill reports drift for a person to judge.
- It is mechanical: it compares versions and pins against a data file, with no reading of prose, README or recipe shape.
- It runs on every host kind, on every push, so it needs a pinned, installable program; the skill runs in an agent session.

The wave file names the CLI tag (`[tools] cli`), and the CLI reads the wave file, so where the file lives decides whether that is a loop.

## Decision

### Scope
- `rustyfarian-cli wave check` and `wave canary` are in scope, with the prototype's semantics and check IDs.
- The carve-out is narrow: the CLI gates on versions and pins named in a wave file, and nothing else.
- The rules (`wave.md`), the versions (`conventions/waves/*.toml`), and W05, W12 and W14 stay with rustyfarian-ci and the skill.
- The other topics (`card`, `ci`, `just`, `bench`, `pogo`) stay a non-goal; a second carve-out needs its own ADR.
- The non-goal in `VISION.md`, `AGENTS.md` and `README.md` names the wave version gate as its one exception.

### 1. Wave files stay outside the binary
- The directory is `--waves DIR`, else `$RUSTYFARIAN_CI/conventions/waves`; with neither, the command fails with exit 2 and names both.
- The prototype's third fallback, "next to the script", has no meaning for an installed binary and is dropped.
- Not embedded: a wave names `tools.cli`, so an embedded wave would have to name the tag of the release that embeds it, and every new wave would need a CLI release first.
- Not fetched: `check` promises no network, and a fetch adds a second pin (the rustyfarian-ci tag) inside the binary.
- With the files outside, the loop is only an ordering, which `wave.md` already has: rank 0 tags the tools, then the wave that names them opens.
- The wave file format becomes a contract between the two repos: a format change ships in a CLI release before a wave uses it.

### 2. Requirements: `semver` parses, the prototype's rules compare
- New dependency: `semver = "1"` (MIT OR Apache-2.0, no build script, no transitive crates; static musl builds unaffected).
- A requirement is accepted only as exactly one comparator with operator caret or exact; `~`, `>=`, `*`, wildcards and comma lists are rejected.
- An exact requirement names a full version: `=1.2` is rejected, because Cargo reads it as any `1.2.x`, which is no pin.
- The comparison is the prototype's, on the parsed fields: an exact wave wants the same exact requirement; a caret wave wants the same semver line and a minimum at least the wave's.
- `semver` decides what parses, so the CLI accepts and rejects what Cargo does; the known differences from the prototype's regex are listed in the feature doc and the parity report.
- Messages quote the requirement as written in the file, not `semver`'s normalised form.

### 3. Lines from `toml` spans, `# wave-pin:` from the raw text
- `toml::de::DeTable::parse` (the `toml` crate and features already in use) gives a span for every key and value; the line is counted from the byte offset.
- A finding points at the line of the dependency's key, or of its `[….dependencies.<crate>]` header, as the prototype does.
- `# wave-pin: <reason>` is searched in the raw text: on that line, or in the comment lines directly above it.
- Spans fix the prototype's wrong lines (a same-named key in `[features]`, the same crate in two tables); each such change is reported in the parity run.

### 4. Repo files from `git ls-files`
- `git -C <repo> ls-files -z` through `proc::command`; when git fails or lists nothing, a directory walk that skips `target`, `tmp`, `vendor`, `node_modules`, `.git` and `.claude`.

### Output and exit codes
- A title line, then one line per finding, `<ID> <fail|warn> <file>:<line>: <text>`, sorted by ID and location, then `<n> failed, <m> warnings`; all on stdout, in the prototype's layout.
- Under `GITHUB_ACTIONS=true`, each finding also prints `::error` or `::warning` with `file`, `line` and `title=wave <ID>`.
- Exit 0: no failing finding; exit 1: at least one, or a runtime error (`error: …` on stderr); exit 2: usage (including a `--repo` that is not a directory), no wave files, or an unreadable wave file (ADR-001).
- `canary` runs `cargo` as a subprocess from its scratch directory, so the calling repo's `.cargo/config.toml` or toolchain file does not reach it; a `--keep DIR` inside a repo still picks up that repo's.
- `$CARGO_HOME/config.toml` and every `.cargo/config.toml` above the scratch directory reach the resolve too.
- The scratch manifest ends with an empty `[workspace]` table, so the scratch crate is its own workspace root and `--keep DIR` inside a Cargo workspace resolves.
- Each `--patch CRATE=PATH` is checked against the final lockfile: a path package of that name must exist and the crate must not be under `[[patch.unused]]`, else W13 names the crate and the path.
- With `--patch`, a fourth call, `cargo metadata --format-version 1 --locked`, gives each path package's `manifest_path`; it must canonicalise to the requested checkout's `Cargo.toml`, else W13 names the crate, the requested path and the directory cargo used.
- A family or one-copy crate locked from a local path or a git URL (any `source` other than `registry+` or `sparse+`), with no `--patch` for it, fails W13.
- The scratch requirement stays `"*"`, which does not select a pre-release, so a pre-release checkout fails that check instead of being canaried.

## Consequences
- No family repo needs Python for the wave check; `scripts/wave-check.py` goes once parity is shown.
- `host-checks.yml` must install a pinned CLI binary for `check: wave`: a download per run, and a second pin beside `@v1`.
- A fix to the check reaches the repos only through a CLI release and a wave (or a pin bump) that names it.
- The CLI now has a contract outside the bench: the wave file format and the W-IDs; they belong in the contract list of `AGENTS.md`.
- The non-goal is no longer absolute, which invites the next carve-out; the test for one is "a gate on data, run on every host".
- rustyfarian-ci changes, out of scope here:
  - the `wave` and `ci-wave` recipes in `wave.md` call `rustyfarian-cli wave check`;
  - `wave.md` "The Check" and "The Canary" name the CLI instead of the script;
  - `host-checks.yml` installs the pinned binary and still checks out `conventions/waves`;
  - `tools.cli` in the wave file names the first tag that has `wave check`;
  - `scripts/wave-check.py` is removed.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| Keep the Python script in rustyfarian-ci | No non-goal change, no binary install in CI | Python 3.11+ on every host; no tests; a second language for gates | Against "no consumer needs Python" |
| A separate Rust binary in rustyfarian-ci | Non-goal untouched; rules and checker in one repo | A second release pipeline and install pin | One versioned family binary already exists |
| Embed the wave files | No checkout, no `RUSTYFARIAN_CI` | Circular with `tools.cli`; a CLI release per wave | See decision 1 |
| Fetch the wave files at a pinned tag | No checkout | Network in `check`; a pin inside the binary | See decision 1 |
| Hand-rolled requirement parser | Byte-for-byte prototype parity | Own code for what Cargo's parser does; accepts forms Cargo rejects | "Prefer proven crates" |
| `VersionReq::matches` for the comparison | Less own code | Differs from the prototype on pre-releases; no reason text | Parity, and the four reasons are the message |
| Regex over raw text for lines | Prototype parity | Wrong line on same-named keys | Spans cost no dependency |
| `toml_edit` | Spans and comment decor | New dependency built for editing | `toml` spans plus a ten-line scan suffice |
