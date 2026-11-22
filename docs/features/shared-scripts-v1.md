---
gate: none
desk-work: available
---

# Feature: Shared host scripts as subcommands v1

Ports the three byte-for-byte copied scripts from `rustyfarian-ci/scripts/` into a `host` subcommand group.
`doctor.sh` gets its own feature doc; `blink.sh` and `release.sh` stay in rustyfarian-ci (not copied to consumers).

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `host target`, `host ramdisk attach\|detach\|prune\|mounted` | Top level stays reserved for bench commands | Top-level `host-target` + `ramdisk`; flat `ramdisk-attach` |
| hdiutil, diskutil, lsof stay subprocesses | macOS-only tools with no better native API | Native statfs/proc scanning (more code, less portable) |
| Prune scan is native Rust (mtime walk, symlink checks, size, remove) | The fragile part of the script; testable on Linux with a temp dir | Shelling out to find, du, rm |
| Outputs, exit codes and env vars may change from the scripts | Consumers adapt when they migrate; no byte-identical contract | Contract-identical port; `.sh` fallback shim |
| `host target` reads `rustc -vV` as a subprocess | Needs the user's active toolchain, not the build-time one | Compile-time `TARGET` env (wrong for cross toolchains) |
| `host ramdisk mounted` answers by exit code only (0 mounted, 1 not), prints nothing | Exit codes compose with `if`/`&&`; consumers wrap it themselves where `just`'s `shell()` needs text | Print `true`/`false` and always exit 0 (script behaviour) |
| macOS `attach`/`detach` get a manual check on a Mac, recorded in the session log | No macOS runner in the devcontainer or Linux CI; the logic worth testing (prune) runs on Linux | macOS CI job (cost, runner setup) |

## Constraints
- Prune keeps the script's safety rules: refuse a symlinked `targets/` or namespace, skip symlinked trees.
- Prune also refuses a symlinked RAM disk root, since `diskutil info` succeeds for a link to any mounted volume.
- Prune skips a tree whose lock check cannot answer (lsof missing or failing), never treating it as stale.
- A failed removal is reported on stderr and makes prune exit 1.
- Prune skips a tree whose scan fails, so a failed scan never reads as stale.
- Prune skips a tree whose `.cargo-lock` is held open (lsof), since a no-op build writes no files.
- Prune days default to 7, minimum 1.
- RAM disk stays `/Volumes/RustBuilds` with `targets/{hal,idf,avr}/<repo>` namespaces, created on attach.
- Size is validated on attach only, so detach and prune work with a bad size setting.
- `ramdisk` commands fail with a clear error on non-macOS hosts; `mounted` reports not-mounted instead.
- Mounted means a live volume per `diskutil info`, never a bare `/Volumes/<name>` directory check.
- No consumer repo or rustyfarian-ci change is part of this feature.
- Every build and test call goes through `just verify`.

## Open Questions
- [x] Load-time safety: exit code only, no output (see Decisions).
- [x] Distribution gate: lifted for the test phase by ADR-003 (`just install` from a local checkout); the release channel is decided after internal testing.
- [ ] Script retirement: when does rustyfarian-ci drop the canonical scripts and the `conventions/just.md` table (separate PR there)?
- [x] macOS coverage: manual check (see Decisions).

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [ ] Documentation updated

## Session Log
- 2026-11-22 — Feature doc created via /feature dialog from rustyfarian-ci `scripts/` at `main`
- 2026-11-24 — Decided `mounted` exit-code-only and manual macOS check; implementing `host target` only
- 2026-11-29 — Implemented `host ramdisk attach|detach|prune [DAYS]|mounted` (macOS only, runtime-gated; other OS fails with exit 1, `mounted` exits 1 silently). Bad DAYS is now a clap usage error (exit 2); a lock check that cannot answer (lsof missing or unclear) skips the tree instead of pruning it; a failed removal is reported and exits 1. Manual macOS attach/detach check still pending.
