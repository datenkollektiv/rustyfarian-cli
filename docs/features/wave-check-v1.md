# Feature: Wave check v1

Port of `rustyfarian-ci/scripts/wave-check.py` to `rustyfarian-cli wave check` and `wave canary`.
Scope and the four design points are decided in [ADR-012](../adr/012-wave-check.md); the rules are `rustyfarian-ci/conventions/wave.md`.

```
rustyfarian-cli wave check  [--repo DIR] [--waves DIR] [--wave NAME] [--release]
rustyfarian-cli wave canary [--waves DIR] [--wave NAME] [--patch CRATE=PATH]... [--keep DIR]
```

## Decisions
| Decision | Reason | Rejected Alternative |
|---------:|:-------|:---------------------|
| Finding texts, check IDs, sort order and layout are the prototype's, byte for byte | Parity is shown with a plain `diff` | A new format |
| Sort by `(ID, location)` as strings, stable | The prototype's order: `Cargo.toml:10` before `Cargo.toml:9` | Sorting by line number |
| `wave check` has its own `--repo`, else the top-level `--repo`, else `.` | `wave.md` writes `check {{ args }}` | Top-level `--repo` only |
| Pure logic in the lib (`src/wave/`), git and cargo in the binary (`src/wave_cmd.rs`) | `proc` is a binary module; the lib stays process-free, like `bench_config` | One module |
| `--patch` is parsed by clap; a missing `=` is a usage error | The prototype raised a traceback | Parsing in the command |
| The scratch manifest is written with TOML string escaping | A patch path with `"` or `\` broke the prototype's manifest | String formatting |
| `canary` runs cargo with the scratch directory as working directory | The calling repo's `.cargo/config.toml` or toolchain file must not reach the resolve (a `--keep DIR` inside a repo still gets that repo's) | `--manifest-path` only |
| An unknown `--wave` in `canary`, a missing `cargo`, an unreadable root `Cargo.toml` or lockfile: `error: …`, exit 1 | The prototype raised a traceback | Reproducing the crash |
| Every `--patch` is checked against the final lockfile (W13) | Cargo skips a patch it does not select, a pre-release checkout under `"*"` for one, and still exits 0 | Trusting cargo's exit code |
| The scratch manifest ends with an empty `[workspace]` table | A `--keep DIR` inside a Cargo workspace failed with "believes it's in a workspace when it's not" | Telling the user to keep it elsewhere |
| `--patch` takes the package from `cargo metadata`, compared by `manifest_path` | The lockfile only says some path package has the name; a `[patch]` in a parent `.cargo/config.toml` can win over `--patch` and still pass | Reading the lockfile alone |
| A family or one-copy crate from a local path or a git source without `--patch` fails W13 | It is not the registry copy a new consumer gets | Ignoring path packages |
| `RELEASE_ALLOW_OLD_WAVE` is not read | The prototype does not read it; the release recipe owns the opt-out | Porting it |

## Constraints
- `check` reads files only: no cargo, no network, nothing written; `git ls-files` is its one subprocess.
- cargo and git start through `proc::command`; cargo is a fake script on `PATH` in the tests.
- Requirement comparison, manifest scanning, lockfile duplicates, pin scanning, the scratch manifest and the lockfile verdict are tested without a process.
- One new dependency, `semver`; the static musl builds keep working.
- Gaps of the prototype against `wave.md` are kept, not fixed, so the two can be compared:
  - a `.cargo/config.toml` that does not parse is skipped without a finding;
  - `[replace]` keys in `name:version` form and renamed `[patch]` entries are missed;
  - the W06–W08 patterns match as the prototype's do, false positives included (`'v6.1'` in single quotes, `${{ … }}`);
  - a single off-wave copy in the canary names no requirer; only a duplicated crate does;
  - "a workspace declares a wave crate once" is not enforced;
  - W11 fires on any wave other than the current one, also one ahead of it;
  - when every wave is a draft, the newest draft is current;
  - under `--release` a declared draft fails W11 with "wave <name> is a draft; nothing releases on a draft" instead of the not-current finding, as `wave-check.py:364` does.

## Known differences from the prototype
Each is reported again in the parity run when it shows.

- **Lines:** taken from TOML spans, so a same-named key in `[features]` or a second dependency table no longer gives a wrong line, and quoted keys no longer give `:0`.
- **Requirements Cargo rejects:** leading zeros (`01.2`) and a pre-release without a patch (`1.0-rc.1`) are now "use a caret or an exact requirement".
- **Partial exact requirements:** `=1` and `=1.2` are rejected, in a wave file (exit 2) and in a repo (W02/W03, "an exact requirement needs a full version"); Cargo reads them as a range, and the prototype took them as `1.2.0`.
- **Build metadata:** `0.9.1+x` parses; a locked version such as `1.2.3+spec` is no longer off the wave in the canary.
- **Repo directory:** a `--repo` that is not a directory is exit 2; the prototype scanned nothing and passed. An unreadable repo root is a runtime error (exit 1); an unreadable subdirectory is skipped.
- **Wave directory:** no "next to the script" fallback; no wave files is exit 2, not 1.
- **Errors:** tracebacks and `wave-check: …` become `error: …`; clap accepts no abbreviated options.
- **W02 `unreadable manifest: …`:** the parser's message text differs.
- **File list:** `git ls-files -z`, so non-ASCII paths are found.
- **Line breaks:** only `\n` and `\r\n` end a line; Python also split on form feed and a few Unicode separators.
- **Own version:** `package.version` must be a full version, as Cargo demands; `0.9` is now W03, and `0.9.3+build` is accepted.
- **Non-UTF-8 manifest:** below the repo root it is W02 `unreadable manifest: not UTF-8` and the run goes on; the prototype crashed.
- **Control characters:** anything read from a file shows them as `?` in a finding, so file content cannot start an output line or forge a GitHub workflow command; the two W13 texts with cargo's stderr keep their line breaks, with continuation lines indented four spaces and only the first line in the GitHub annotation.
- **`--keep DIR`:** an empty value is a usage error; refused when DIR is not empty and not an earlier `wave-canary` scratch crate; the prototype overwrote `Cargo.toml`, `src/lib.rs` and `Cargo.lock` there.
- **`--patch CRATE=PATH`:** CRATE takes letters, digits, `_` and `-`; anything else is a usage error.
- **Unused `--patch`:** a patch that is not in the lockfile as a path package, or is listed under `[[patch.unused]]`, is a W13 failure naming the crate and the absolute path; the prototype passed silently.
- **Pre-release checkout:** it cannot be canaried, because the scratch requirement is `"*"`; the finding says so.
- **Patch source:** with `--patch` a fourth cargo call, `cargo metadata --format-version 1 --locked`, runs on the final lockfile.
- Every path package of the patched name must have a `manifest_path` that canonicalises to the requested `<PATH>/Cargo.toml`; equality, not containment, because cargo does not search subdirectories.
- Another checkout (a `[patch]` in a parent `.cargo/config.toml`, or a path dependency of another checkout) fails W13 naming both directories; a path that cannot be canonicalised is a failing finding too.
- **Local path or git source without `--patch`:** a family or one-copy crate locked without a `source` (a path) or with one that does not start with `registry+` or `sparse+` (for example `git+…` from a `[patch]` in a cargo config), other than the scratch crate and the `--patch` crates, fails W13; the prototype did not look.
- Known consequence: a patched checkout A that pulls family crate B through its own path dependency is red until `--patch B=PATH` is passed too.
- The Python prototype has none of these checks.
- **Same crate twice:** `--patch pennant=A --patch pennant=B` is a usage error (exit 2); the prototype kept the last.
- **Scratch workspace:** the Python prototype has both holes (no `[workspace]` table, no unused-patch check); they are fixed here, not kept for comparison.
- **Scratch directory on error:** a runtime error after the temporary directory was created names it.

## Open Questions
- [ ] GitHub annotations do not escape `%`, as in the prototype; escape it once the script is gone?

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Parity run against six repos reported
- [x] Documentation updated
- [x] `wave canary` run against crates.io; steps and the recorded run in [the runbook](../runbooks/wave-canary.md)
- [ ] rustyfarian-ci switched to the CLI and `scripts/wave-check.py` removed

## Session Log
- 2026-12-03 — Feature doc created with ADR-012; prototype baseline for the six parity repos captured in `tmp/wave-parity/`
- 2026-12-03 — `wave check` and `wave canary` implemented; ws2812, network, peripherals, power, knob and rgb-clock give the prototype's output byte for byte with `--wave 2026-12`, also under `GITHUB_ACTIONS=true`; review fixes applied
- 2026-12-03 — ADR-012 accepted; an exact requirement without a full version is now rejected
- 2026-12-03 — First real `wave canary` run by the maintainer against `2026-12`: 18 family crates resolved, 6 W13 failures, all from published crates still on older lines
