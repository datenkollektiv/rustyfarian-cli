# rustyfarian-cli — development tasks
# Recipe names follow the family contract in rustyfarian-ci/conventions/just.md.

# act: a local rustyfarian-ci checkout if RUSTYFARIAN_CI points at one, otherwise the pushed @v1.
ci_dir := env("RUSTYFARIAN_CI", "")
ci_repo_flag := if ci_dir != "" { '--local-repository "datenkollektiv/rustyfarian-ci@v1=' + absolute_path(ci_dir) + '"' } else { "" }

# The minimum Rust version: Cargo.toml's rust-version, read once for `setup` and `msrv`.
rust_version := `sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml`

# list available recipes (default)
_default:
    @just --list

# --- Build & Check --------------------------------------------------------

# build the CLI binary
[group('Build & Check')]
build:
    cargo build

# build the CLI binary with release optimisations
[group('Build & Check')]
build-release:
    cargo build --release

# format the code (modifies files)
[group('Build & Check')]
fmt:
    cargo fmt --all

# check formatting without modifying files
[group('Build & Check')]
fmt-check:
    cargo fmt --all -- --check

# read-only, offline, host-only gate: format check, clippy, tests
[group('Build & Check')]
verify: fmt-check ci-clippy ci-test

# format, then verify — the only gate that modifies files
[group('Build & Check')]
pre-commit: fmt verify

# --- Test -----------------------------------------------------------------

# refresh the bench/*.toml fixture copies from the sibling consumer repos (read-only on them; needs rsync)
[group('Test')]
sync-bench-fixtures:
    #!/usr/bin/env bash
    set -euo pipefail
    command -v rsync >/dev/null || { echo "sync-bench-fixtures: rsync not found" >&2; exit 1; }
    for repo in ws2812 power; do
        src="../rustyfarian-$repo"
        dest="tests/fixtures/$repo"
        if [ ! -d "$src/bench" ]; then
            echo "sync-bench-fixtures: $src/bench not found; clone the sibling repo first" >&2
            exit 1
        fi
        dirty=no
        if [ -n "$(git -C "$src" status --porcelain bench)" ]; then
            dirty=yes
            echo "warning: $src/bench has uncommitted changes; the SOURCE commit will not describe the copy" >&2
        fi
        rm -rf "$dest/bench"
        mkdir -p "$dest/bench"
        # only scenario definitions: never the git-ignored local file, logs or results
        rsync -a --prune-empty-dirs \
            --exclude='bench.local.toml' --exclude='logs/' --exclude='results.jsonl' \
            --include='*/' --include='*.toml' --include='bench.local.toml.example' --exclude='*' \
            "$src/bench/" "$dest/bench/"
        {
            echo "repo: rustyfarian-$repo"
            echo "branch: $(git -C "$src" branch --show-current)"
            echo "commit: $(git -C "$src" rev-parse HEAD)"
            echo "dirty: $dirty"
        } > "$dest/SOURCE"
        echo "synced $dest"
    done
    # power's real local file holds real MACs and is git-ignored: use the synthetic stand-in
    cp tests/fixtures/power-local.toml tests/fixtures/power/bench/bench.local.toml
    echo "fixtures changed? run 'just sync-list-golden' to refresh tests/fixtures/power/list.expected"

# refresh the `list` golden from the Python bench client (needs ../rustyfarian-bench/.venv; verify stays Python-free)
[group('Test')]
sync-list-golden:
    #!/usr/bin/env bash
    set -euo pipefail
    py="../rustyfarian-bench/.venv/bin/rustyfarian-bench"
    [ -x "$py" ] || { echo "sync-list-golden: $py not found; create the venv in ../rustyfarian-bench first" >&2; exit 1; }
    mkdir -p tmp
    out="$(mktemp tmp/list-golden.XXXXXX)"
    # write to a scratch file first, so a failing run never truncates the committed golden
    "$py" --repo tests/fixtures/power list > "$out"
    mv "$out" tests/fixtures/power/list.expected
    echo "wrote tests/fixtures/power/list.expected"

# --- CI -------------------------------------------------------------------

# CI job: check formatting
[group('CI')]
ci-fmt: fmt-check

# CI job: lint all targets, warnings are errors
[group('CI')]
ci-clippy:
    cargo clippy --all-targets -- -D warnings

# CI job: run the tests
[group('CI')]
ci-test:
    cargo test

# CI job: cargo-deny advisories, licences, bans and sources (needs the network)
[group('CI')]
ci-deny: deny

# CI job: cargo-audit advisories (needs the network and cargo-audit)
[group('CI')]
ci-audit:
    cargo audit

# check dependencies: advisories, licences, bans, sources (needs the network)
[group('CI')]
deny:
    cargo deny check

# bump one dependency in Cargo.lock only (needs the network): `just update-dep serde_json`, or pin with `just update-dep serde_json 1.0.157`
[group('CI')]
update-dep crate version="":
    cargo update -p {{ crate }} {{ if version == "" { "" } else { "--precise " + version } }}

# build and test on the minimum Rust version in Cargo.toml's rust-version (installed by `just setup rust`)
[group('CI')]
msrv:
    #!/usr/bin/env bash
    set -euo pipefail
    [ -n "{{ rust_version }}" ] || { echo "no rust-version in Cargo.toml" >&2; exit 1; }
    echo "MSRV {{ rust_version }}"
    cargo +"{{ rust_version }}" test --locked --target-dir target/msrv

# full local CI gate: verify, then deny
[group('CI')]
ci: verify deny

# run CI jobs via act: all jobs, or one (`just act fmt`; requires Docker + act)
[group('CI')]
act job="":
    act {{ if job == "" { "" } else { "-j " + job } }} --pull=false -P ubuntu-latest=catthehacker/ubuntu:act-latest {{ ci_repo_flag }}

# --- Setup ----------------------------------------------------------------

# install what a fresh clone is missing: rust | tools (default: both)
[group('Setup')]
setup component="":
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{ component }}" in
        ""|rust|tools) ;;
        *) echo "setup: unknown component '{{ component }}' (use rust or tools)" >&2; exit 1 ;;
    esac
    if [ -z "{{ component }}" ] || [ "{{ component }}" = rust ]; then
        rustup component add rustfmt clippy
        [ -n "{{ rust_version }}" ] || { echo "setup: no rust-version in Cargo.toml" >&2; exit 1; }
        rustup toolchain install "{{ rust_version }}" --profile minimal
    fi
    if [ -z "{{ component }}" ] || [ "{{ component }}" = tools ]; then
        command -v cargo-deny >/dev/null 2>&1 || cargo install --locked cargo-deny
        command -v cargo-audit >/dev/null 2>&1 || cargo install --locked cargo-audit
        command -v act >/dev/null 2>&1 || echo "hint: install act and Docker to run CI locally (e.g. brew install act)"
    fi

# install the CLI for the current user into $CARGO_HOME/bin (usually ~/.cargo/bin); re-run to update (extra flags go to cargo, e.g. --offline)
[group('Setup')]
install *flags:
    cargo install --path . --locked --force {{ flags }}

import? '.devcontainer/yolo.just'
