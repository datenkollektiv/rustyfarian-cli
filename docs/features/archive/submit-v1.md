---
gate: none
desk-work: available
---

# Feature: submit v1

The client side of `serve`: build here, upload the image and scenario, optionally wait and exit like `run`.
Contract: `../rustyfarian-bench` `client.py` (`cmd_submit`), `cli.py` (`submit`, `_add_bench`), `remote.py` (`remote_violations`, `EXIT`), README "Remote bench".
Needs `board-save-image-v1.md` for consumers whose `image` command calls the CLI.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Flags as Python: `<BOARD> <EXAMPLE> --bench --check --image --no-build --wait` | Consumer flags are a contract (AGENTS.md) | New flag names |
| `--no-build` skips the build only; the `image` command still runs | Python's code does this (its help text says otherwise) | Following the help text |
| Remote-violation check ported, exit 2 before any build | Fails fast instead of after a minutes-long build; server still enforces | Server answer only (power's ask) |
| Body sends `mac` and `baud` from bench.toml only, never bench.local.toml | Python's `committed_mac`/`committed_baud`; local MACs stay local | Merged board values |
| Trust: `RUSTYFARIAN_BENCH_CA` as the one root, no public roots | [ADR-010](../adr/010-bench-client-transport.md) | OS store; webpki-roots |
| Reuse ADR-007's rustls connector shape, separate bench config | One TLS code path; bench allows http and has its own env | Sharing fleet's config |
| `boards` and remote `flash` left out | Nice-to-have; not needed for power's acceptance check | Porting the whole client |

## Constraints
- Exit codes: 0 pass, 3 unverified/incomplete, 1 other verdict or build/image failure, 2 config error or unreachable host, 130 Ctrl-C.
- Ctrl-C while waiting leaves the job running and says so.
- `--bench` wins over `RUSTYFARIAN_BENCH_URL`; an empty variable counts as unset; neither set is a usage error.
- A token goes over plain `http://` only to loopback; loopback skips any proxy.
- The token is printable ASCII, never printed, and never follows a redirect.
- `--wait` polls `GET /jobs/<id>?offset=N` once a second and streams the log without ANSI CSI sequences, other control characters except newline and tab shown as `?` (ADR-010).
- Ctrl-C during the job upload exits 130 and says the upload may already have reached the bench host.
- Server errors print `<url>: <code> <detail>`; 401 adds the token hint, a TLS verify failure adds the CA hint.
- POST timeout 120 s, GET timeout 30 s, as Python.
- Output and messages match Python's `• `/`! ` lines where the CLI already mirrors `ui`.

## Open Questions
- [x] The real bench host is https with a private CA, TLS 1.3; `RUSTYFARIAN_BENCH_CA` plus a token works.
- [x] Job log: complete ANSI CSI sequences are dropped, also when split across poll replies (user decision 2026-11-30).

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated
- [x] Hardware pass: power's `c3-supermini/retention` passed 3/3 on the real host, hal and idf (2026-11-30)

## Session Log
- 2026-11-30 — Feature doc created via /feature dialog from power's remote bench request
- 2026-11-30 — Implemented (`submit`, `bench_http`, `bench_remote`); review findings fixed; README and reply to power written; the hardware pass is still open
- 2026-11-30 — Accepted by power: https + CA + token remote pass on both tiers; `c3-supermini` stands in for `c3-mini1`, which the host lacks
