---
gate: external
gate-note: the fleet backend's lab recipes enrol and rotate a device with `--gopass` against a real gopass store
desk-work: available
---

# Feature: fleet targets gopass v1

`fleet targets create|rotate --gopass <path>`: the device token goes into gopass only and is never shown.
Asked for by the fleet backend on 2026-12-12 (ask 1) and chased on 2026-12-27; today `check` refuses a stdout that is not a terminal, so onboarding takes two terminals and the token sits on screen and on the clipboard.
With the flag, the token goes only to `gopass insert -f` on stdin, the command prints one `ok` line, and a distinct exit code says when the server changed but the store failed; without it, nothing changes.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `--gopass <path>` on both `targets create` and `targets rotate` | Both issue a token; the request names both | Create only |
| Without the flag, the terminal rule, the output and the exit codes stay as they are | A pipe must still never receive a token | Relaxing the terminal rule |
| The server issued a token that could not be stored: exit 5, not 4 (user decision) | 4 already means credentials rejected for every fleet command; a recipe must tell the two apart | The request's example 4 |
| Path rule: segments split on `/`, each `[A-Za-z0-9._-]+`; no empty segment, no `.` or `..`, no segment starting with `-`; the last segment is the device id; no fixed prefix (user decision) | Binds the entry to the device and keeps the path off gopass's option parser; the store layout stays the operator's | A fixed prefix; any path |
| Preflight before any server call: the id (usage, exit 2), `--confirm` (rotate; a mismatch stays exit 1 as today), then the path rule, `gopass` on `PATH` and `gopass ls --flat` (exit 2) | A refusal must leave the server unchanged | Checking after the write |
| `gopass` is resolved to an absolute path: a regular file with an exec bit; empty and relative `PATH` entries are skipped | A relative entry would run whatever sits in the current directory | Spawning `gopass` by name |
| `ls --flat` must succeed and match exactly (after trimming `\r`): create refuses an existing entry; both refuse a path that is a directory (a line starting `<path>/`) or lies below an existing entry (a proper ancestor equals a line) | `insert -f` would silently overwrite; rotate is meant to overwrite the entry | A fuzzy or prefix match |
| Fixed argv `[<abs>, insert, -f, <path>]`; the token on stdin, then stdin closed; a broken pipe is ignored and the child's status decides | Never on argv; one shape to review | `gopass insert` with the token in argv; a temp file |
| The child gets a cleared environment plus `HOME`, `PATH`, `GNUPGHOME`, `GPG_TTY` and `GOPASS_*` (`proc::gopass_command`, ADR-015 amendment) | It receives a device token; no fleet, bench, portal or SOPS variable may reach it | The deny-list of `proc::command` |
| The child's stdout and stderr go to our stderr line by line, and any line holding the token is dropped | A gopass that echoes its input must not leak the token; the request said "to stderr", the filter is an addition | Passing the output through unfiltered; hiding it |
| Timeouts: 15 s for `ls`, 60 s for `insert` (a pinentry prompt included); on expiry `kill` then `wait`; no environment knob | A hung child must not hang a recipe; a person can answer pinentry in a minute | No timeout; a configurable one |
| The child stays in our process group; SIGINT is absorbed (`signal_hook::flag::register`) just before the request that changes the server (the gopass path only), never earlier, so the HTTP reads stay interruptible | pinentry keeps the terminal; Ctrl-C reaches gopass, and its death is exit 5 with a recovery line instead of a silent abort | A new process group; absorbing SIGINT for the whole command |
| `zeroize` best effort: `Token` is `ZeroizeOnDrop`, the rotate body and the create answer are `Zeroizing<String>` (ADR-013 note) | Fewer copies of the token linger in memory | No scrubbing; claiming a full scrub |
| Success prints `ok <id>: token in gopass <path>` on stdout and no "shown once" warning; rotate with an open action still warns (2001) on stderr | One line a recipe can read | The terminal output |
| Exit 5 text: the device holds a valid token stored nowhere, the entry may be absent or incomplete, (rotate) the old entry no longer works, the gopass status, and the recovery `fleet targets rotate <id> --confirm <id> --gopass <path>` (plus `--open-action` when it was used); never the token | The operator recovers in one command; no automatic rollback | Rolling back on the server |
| Lost or refused hints name `rotate … --gopass <path>` (and `--open-action`) when the flag was used | The recovery keeps the token out of sight | The terminal-only hint |
| Ask 2 (`fleet targets delete`) is deferred; ask 1 ships alone as 0.3.1 | Additive and ready; ask 2 needs its own design | Holding ask 1 back |

## Constraints
- The token never reaches argv, stdout, our stderr, an error chain or `Debug` output.
- Tests never run the real gopass: unit tests use a fake behind a trait, integration tests a `#!/bin/sh` fake on a temporary `PATH`.
- Only `src/targets.rs` may call `proc::gopass_command` (a caller-scan test in `src/proc.rs` pins it).
- Exit codes with the flag: `0`, `1` runtime error or a `--confirm` mismatch, `2` usage or gopass preflight, `3` unreachable, `4` credentials rejected, `5` token issued but not stored.
- Every server write is sent once, never retried (ADR-008).

### Residuals
- A timeout kill can leave pinentry or gpg-agent behind as an orphan. The output readers are detached and get a 1 s grace after the child ends, so such a grandchild holding the pipes cannot hang the call.
- The output filter matches the literal token within one line only; a gopass that prints it encoded or split across lines is forwarded unchanged. gopass's stderr goes to ours, so do not log it.
- A Ctrl-C between the server's answer and the handler registration is not possible (the handler is set before the write); one during the `ls` preflight ends the process, which is harmless.
- Buffers inside ureq and rustls, and `serde_json::Value` copies, are not scrubbed.
- A hostile `gopass` on `PATH` still gets the token and can leak it; the filter only covers its output to us.
- Between `ls` and `insert` another writer can create the entry; for create, the server's own check on the device id is the real guard.
- Two operators acting on the same device at once can leave gopass holding a superseded token: a `rotate` that runs between a `create`'s POST and its insert is overwritten by the older token; the CLI takes no lock.
- `insert -f` stays on create: gopass has no create-if-absent, and without `-f` its overwrite question would read the token from stdin.

## Open Questions
- [ ] Ask 2, `fleet targets delete` (with the optional gopass removal), waits for its own design.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-12-27 — Requested by the fleet backend (2026-12-12, chased 2026-12-27); user decisions on exit 5, the path rule without a prefix, the ADR notes and the `zeroize` dependency; ask 2 deferred; designed by a workflow
- 2026-12-27 — Implemented test-first, reviewed, shipped in v0.3.1; a review's no-clobber blocker declined (`insert -f` kept, concurrent-operator residual named)
