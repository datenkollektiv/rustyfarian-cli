---
gate: none
desk-work: available
---

# Feature: bench config loading v1

Ports `load()` from `../rustyfarian-bench/src/rustyfarian_bench/config.py`: `bench/bench.toml`, `bench/bench.local.toml` and every `bench/<board>/*.toml` scenario.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Full `load()` parity, scenarios and steps included | `list`, the next item, prints scenarios | Boards and local overrides only |
| Excluded: `find`, `render_prompt`, CLI tests | Each arrives with the command that uses it | Port all of `config.py` now |
| `fancy-regex` validates step patterns | Consumers use `(?!…)` lookahead (42 lines) | `regex` crate; `pcre2` (C dependency) |
| Hand-written `str.format` grammar for placeholders | Keeps conversions, specs, nested-field checks exact | Accept only `{name}` |
| `toml::Value` plus hand validation, no serde derive | Python's messages and ignore-unknown rules must match | `#[derive(Deserialize)]` structs |
| Loader in a new `src/lib.rs` module | No caller yet; avoids dead code under `-D warnings` | Module-level `allow(dead_code)` |
| `usb_id`/`usb_serial` as Python has them today | rustyfarian-bench ADR-002 `usb_ids` is not implemented | Implement ADR-002 ahead of Python |
| Tests ported by behaviour, regrouped | Rust-idiomatic; same assertions on message substrings | One Rust test per Python test |
| Fixtures: verbatim ws2812 + power `bench/` copies | ws2812 has `usb_id`/`detect`/`reset`; power has a local file | Network only; all five copied |
| Live "loads without error" check on present siblings | Catches drift in all five consumers, no fixture cost | Live only, copies as fallback |
| `just sync-bench-fixtures` refreshes the copies | Records repo, branch and commit in a `SOURCE` note | Manual copying |

## Constraints
- Error messages keep Python's wording and location prefixes (`boards.<key>`, `<file> step N`).
- `bench.toml` must be valid alone; the local file may set only `mac`, `usb_id`, `usb_serial`, `baud`.
- Unknown keys: ignored on boards, top level and scenarios; rejected in `bench.local.toml` and `[[step]]`.
- `committed_mac` and `committed_baud` never come from the local file.
- All five consumer `bench/` trees load unchanged; no consumer edits.
- The copied power tree gets a synthetic `bench.local.toml`; the real one is git-ignored and holds real MACs.
- `just verify` stays offline and read-only; the live check skips with a note when siblings are absent.
- No `list`, `detect`, `run` or other consumer of the config.
- Accepted gaps: TOML 1.1 syntax is accepted where `tomllib` rejects it; integers are `i64`.
- Accepted gaps: mid-pattern `a(?i)b` and variable-width lookbehind load, though Python rejects them.

## Open Questions
- [x] `re` vs `fancy-regex` gaps (`a`/`L`/`u` flags, `\Z`, `{,n}`, error text): none reachable by the five consumers; accepted.
- [x] `str.format` spec: the full `str` mini-language is ported; only non-ASCII width digits differ; accepted.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — Feature doc created via /feature dialog
- 2026-11-29 — Implemented; 14 error/ok cases byte-identical to Python; all five consumers load
