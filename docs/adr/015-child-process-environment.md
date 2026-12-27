# ADR-015: Children get the environment minus this tool's credentials and the SOPS age keys

## Status
Accepted (2026-12-22); amended 2026-12-27 for the gopass child

## Context
A child process inherits the whole environment by default, and `cargo build` hands it to every dependency's `build.rs`.
[ADR-004](004-http-client-and-credentials.md) and [ADR-013](013-portal-secrets-and-transport.md) already strip the fleet, bench and portal secrets in `proc::command`.
[ADR-014](014-portal-psk-store.md) added `sops` as a child, and `sops` finds its age identity in `SOPS_AGE_KEY`, `SOPS_AGE_KEY_FILE`, `SOPS_AGE_KEY_CMD` or `SOPS_AGE_SSH_PRIVATE_KEY_FILE`.
Those variables reached `git`, `espflash`, `cargo` and every other child, although only `sops` needs them.
A review of `portal psk` named this gap, and the feature doc carried it as an open "ADR candidate".

## Decision
- Every child is made by `proc::command`, which removes the fleet, bench and portal secrets and the four SOPS age key variables.
- `proc::sops_command` removes the same tool secrets but keeps the SOPS age keys.
  Only `src/portal/psk/store.rs` may call it; a test fails when any other source file does.
- Cloud KMS credentials (`AWS_*`, `GOOGLE_*`, `AZURE_*` and the like) are out of scope.
  They are host-wide settings that `git`, `cargo` and other tools may legitimately use, so stripping them would break those children.

## Consequences
- A build script, `git` or `espflash` never sees an age key, even when the operator exports one for `sops`.
- An age key must be given to `sops` through one of the four variables or its default key file; a key set under another name is not seen by any child.
- A store that uses a cloud KMS key still works only when those credentials are in the environment, which the CLI leaves alone.
- The list of four variables follows `sops`; a new one needs an edit in `proc.rs`.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| Leave the SOPS variables inherited | No code | Every child, and every `build.rs`, sees the age key | The gap this ADR closes |
| Strip every variable but an allow-list | Strongest | Breaks `PATH`, `HOME`, proxies and toolchain settings of children in ways that are hard to foresee | Too fragile for a build tool |
| Also strip cloud KMS credentials | Covers the other `sops` backends | Host-wide settings that `git` and `cargo` may use | Out of scope; revisit if a store needs them |

## Amendment (2026-12-27)
- `proc::gopass_command` clears the environment and passes only `HOME`, `PATH`, `GNUPGHOME`, `GPG_TTY` and `GOPASS_*`.
- The allow-list rejected in the table above is now used for this one child, because it receives a device token (`fleet targets create|rotate --gopass`, `docs/features/fleet-targets-gopass-v1.md`).
- gopass is not a build tool; it needs only its store, its GPG agent and the terminal for pinentry, so the fragility named above does not apply.
- Only `src/targets.rs` may call it; a caller-scan test in `src/proc.rs` pins that, and another pins the allow-list and proves no fleet, bench, portal or SOPS variable survives.
- The child's output reaches our stderr minus any line holding the literal token; that is a best-effort filter (an encoded or split token passes), not a guarantee.
- Every other child keeps the deny-list of `proc::command`.
