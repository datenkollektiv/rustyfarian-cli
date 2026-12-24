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
[positional-arguments]
update-dep crate version="":
    cargo update -p "$1" ${2:+--precise "$2"}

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
[positional-arguments]
act job="":
    act ${1:+-j "$1"} --pull=false -P ubuntu-latest=catthehacker/ubuntu:act-latest {{ ci_repo_flag }}

# --- Release --------------------------------------------------------------
# The steps of release-plan.md, one recipe each. Commit, merge to main and push stay with the maintainer.
# A recipe reads its argument as "$1" and checks it first; it is never interpolated into the script text.

# set the version in Cargo.toml, Cargo.lock and the README install line: `just release-bump 0.2.0`
[group('Release')]
[positional-arguments]
release-bump version:
    #!/usr/bin/env bash
    set -euo pipefail
    version="$1"
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "release-bump: version must be X.Y.Z (got '$version')" >&2; exit 2; }
    old="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
    [ -n "$old" ] || { echo "release-bump: no version in Cargo.toml" >&2; exit 1; }
    grep -q -- '--tag v[0-9][0-9.]* --locked' README.md || { echo "release-bump: no '--tag vX.Y.Z --locked' install line in README.md" >&2; exit 1; }
    awk -v new="$version" '!done && /^version = "/ { print "version = \"" new "\""; done = 1; next } { print }' Cargo.toml > Cargo.toml.release-bump
    mv Cargo.toml.release-bump Cargo.toml
    sed "s/--tag v[0-9][0-9.]* --locked/--tag v$version --locked/" README.md > README.md.release-bump
    mv README.md.release-bump README.md
    cargo build --quiet
    awk '/^name = "rustyfarian-cli"$/ { getline; print; exit }' Cargo.lock | grep -qx "version = \"$version\"" || { echo "release-bump: Cargo.lock does not say $version" >&2; exit 1; }
    echo "release-bump: $old -> $version in Cargo.toml, Cargo.lock, README.md"

# turn the changelog's [Unreleased] section into [X.Y.Z], dated today, under a fresh empty [Unreleased]
[group('Release')]
[positional-arguments]
release-changelog version:
    #!/usr/bin/env bash
    set -euo pipefail
    version="$1"
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "release-changelog: version must be X.Y.Z (got '$version')" >&2; exit 2; }
    grep -q '^## \[Unreleased\]$' CHANGELOG.md || { echo "release-changelog: no '## [Unreleased]' heading in CHANGELOG.md" >&2; exit 1; }
    if grep -q "^## \[$version\]" CHANGELOG.md; then echo "release-changelog: CHANGELOG.md already has [$version]" >&2; exit 1; fi
    today="$(date +%F)"
    awk -v heading="## [$version] - $today" '/^## \[Unreleased\]$/ { print; print ""; print heading; next } { print }' CHANGELOG.md > CHANGELOG.md.release-changelog
    mv CHANGELOG.md.release-changelog CHANGELOG.md
    echo "release-changelog: [Unreleased] -> [$version] - $today"

# prove origin/main has exactly the tree of the tested commit, before tagging: `just release-same-tree 644cabb` (needs the network)
[group('Release')]
[positional-arguments]
release-same-tree commit:
    #!/usr/bin/env bash
    set -euo pipefail
    # read as an argument, never interpolated: the script text must not depend on what was typed
    commit="$1"
    # a hash, not a branch name: a branch can move after the test
    [[ "$commit" =~ ^[0-9a-f]{7,40}$ ]] || { echo "release-same-tree: commit must be a hash of 7 to 40 hex digits (got '$commit')" >&2; exit 2; }
    git rev-parse --verify --quiet "$commit^{commit}" >/dev/null || { echo "release-same-tree: no unique commit $commit in this checkout" >&2; exit 1; }
    git fetch --quiet origin main
    merged="$(git rev-parse refs/remotes/origin/main)"
    if [ "$(git rev-parse "$commit^{tree}")" != "$(git rev-parse "$merged^{tree}")" ]; then
        echo "release-same-tree: origin/main ${merged:0:7} does not have the tree of $commit:" >&2
        git diff --stat "$commit" "$merged" >&2
        exit 1
    fi
    echo "release-same-tree: origin/main ${merged:0:7} has the tree of $commit"

# show the four host workflows on origin/main's commit; fails unless all four are green (needs the network)
[group('Release')]
release-ci-status:
    #!/usr/bin/env bash
    set -euo pipefail
    git fetch --quiet origin main
    sha="$(git rev-parse origin/main)"
    mkdir -p tmp
    curl -fsS "https://api.github.com/repos/datenkollektiv/rustyfarian-cli/actions/runs?head_sha=$sha&per_page=20" > tmp/release-ci-status.json
    python3 -I - "$sha" tmp/release-ci-status.json <<'PY'
    import json, sys, urllib.request
    sha, path = sys.argv[1], sys.argv[2]
    wanted = ["CI", "Format", "Clippy", "Audit"]
    latest = {}
    for run in json.load(open(path)).get("workflow_runs", []):
        latest.setdefault(run["name"], run)
    green = 0
    for name in wanted:
        run = latest.get(name)
        state = "no run" if run is None else (run["conclusion"] or run["status"])
        print(f"{name:8} {sha[:7]} {state}")
        green += state == "success"
        if run is not None and state == "failure":
            # Name the failed jobs and steps, and what the runner annotated, so the log need not be opened first.
            print(f"         {run['html_url']}")
            for job in json.load(urllib.request.urlopen(run["jobs_url"])).get("jobs", []):
                if job["conclusion"] != "failure":
                    continue
                steps = [s["name"] for s in job.get("steps", []) if s["conclusion"] == "failure"]
                print(f"         job '{job['name']}' failed in: {', '.join(steps) or 'no step named'}")
                notes = json.load(urllib.request.urlopen(job["check_run_url"] + "/annotations"))
                for note in notes:
                    print(f"           {note['annotation_level']}: {note['message'].splitlines()[0][:200]}")
    print(f"release-ci-status: {green} of {len(wanted)} workflows green on {sha[:7]}")
    sys.exit(0 if green == len(wanted) else 1)
    PY

# tag origin/main as vX.Y.Z and move the major tag, after one confirmation (rustyfarian-ci's release.sh; run on main)
[group('Release')]
[positional-arguments]
release-tag version:
    #!/usr/bin/env bash
    set -euo pipefail
    version="$1"
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "release-tag: version must be X.Y.Z (got '$version')" >&2; exit 2; }
    ci="{{ if ci_dir != "" { ci_dir } else { "../rustyfarian-ci" } }}"
    [ -x "$ci/scripts/release.sh" ] || { echo "release-tag: no $ci/scripts/release.sh; set RUSTYFARIAN_CI" >&2; exit 1; }
    "$ci/scripts/release.sh" "$version"
    echo "release-tag: v$version pushed"

# install the tagged release into tmp/install-check and run it (needs the network)
[group('Release')]
[positional-arguments]
release-verify version:
    #!/usr/bin/env bash
    set -euo pipefail
    version="$1"
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "release-verify: version must be X.Y.Z (got '$version')" >&2; exit 2; }
    cargo install --git https://github.com/datenkollektiv/rustyfarian-cli --tag "v$version" --locked --force --root tmp/install-check
    got="$(tmp/install-check/bin/rustyfarian-cli --version)"
    [ "$got" = "rustyfarian-cli $version" ] || { echo "release-verify: installed binary says '$got'" >&2; exit 1; }
    tmp/install-check/bin/rustyfarian-cli --repo tests/fixtures/power list | diff - tests/fixtures/power/list.expected
    echo "release-verify: $got installed from tag v$version, list matches the golden"

# --- Setup ----------------------------------------------------------------

# install what a fresh clone is missing: rust | tools (default: both)
[group('Setup')]
[positional-arguments]
setup component="":
    #!/usr/bin/env bash
    set -euo pipefail
    component="${1-}"
    case "$component" in
        ""|rust|tools) ;;
        *) echo "setup: unknown component '$component' (use rust or tools)" >&2; exit 1 ;;
    esac
    if [ -z "$component" ] || [ "$component" = rust ]; then
        rustup component add rustfmt clippy
        [ -n "{{ rust_version }}" ] || { echo "setup: no rust-version in Cargo.toml" >&2; exit 1; }
        rustup toolchain install "{{ rust_version }}" --profile minimal
    fi
    if [ -z "$component" ] || [ "$component" = tools ]; then
        command -v cargo-deny >/dev/null 2>&1 || cargo install --locked cargo-deny
        command -v cargo-audit >/dev/null 2>&1 || cargo install --locked cargo-audit
        command -v act >/dev/null 2>&1 || echo "hint: install act and Docker to run CI locally (e.g. brew install act)"
    fi

# install the CLI for the current user into $CARGO_HOME/bin (usually ~/.cargo/bin); re-run to update (extra flags go to cargo, e.g. --offline)
[group('Setup')]
[positional-arguments]
install *flags:
    cargo install --path . --locked --force "$@"

import? '.devcontainer/yolo.just'
