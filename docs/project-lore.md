# Project Lore

This file records non-obvious technical discoveries: facts that caused surprising failures, took significant time to debug, or would save a future developer 30+ minutes if known upfront.

Refer to the `/project-lore` skill for recording guidelines.

---

## Devcontainer

**Zed (1.29.3) breaks any `postStartCommand` string that contains spaces or shell operators.**
Zed wraps the string as `/bin/sh -c <string>`, then joins program and args with spaces, unquoted, into a second `sh -c` in `run_docker_exec`.
`sudo /usr/local/bin/init-firewall.sh && install-plugins.sh` therefore runs as a bare `sudo`, which prints its usage text and fails the start with `DevContainerScriptsFailed`.
The array form gets joined the same way, and the object form runs in no fixed order, which could install plugins before the firewall is up.
Fix: make `postStartCommand` one word, a wrapper script baked into the image; see `docs/outbox/agents-toolbox-zed-poststart.md`.

---

## Toolchain & Dependencies

**Enabling `serde_json`'s `preserve_order` feature for one module changes JSON key order for the whole binary.**
Cargo unifies features per crate, so every `serde_json::Value` (e.g. the re-serialised `fleet bundles --json` output) switches from sorted keys to insertion order.
It also pulls `indexmap` and `foldhash`, whose Zlib licence fails `just ci-deny`.
Fix: when one payload needs a fixed key order, write that JSON field by field instead (as `bench_remote::job_body` does).

**Cargo skips a `[patch]` it cannot use and still exits 0; only `[[patch.unused]]` in `Cargo.lock` shows it.**
A requirement such as `"*"` or `"1"` never selects a pre-release, so a checkout at `1.0.158-rc.1` is ignored and the registry copy resolves instead.
Fix: after `cargo generate-lockfile`, require a package of that name without a `source` key and no `[[patch.unused]]` entry (as `judge_lock` in `src/wave/canary.rs` does).

**A `[patch]` in a `.cargo/config.toml` beats the `[patch]` in the crate's own `Cargo.toml`, and the lockfile cannot show it.**
`Cargo.lock` records a path package without its path, so two checkouts of one crate look the same; cargo reads the config from `$CARGO_HOME` and from every directory above its working directory.
Fix: compare `manifest_path` from `cargo metadata --locked` with the canonical path of the checkout that was asked for (as `judge_source` in `src/wave/canary.rs` does).

**A generated crate below a directory with a `[workspace]` manifest does not resolve unless its own manifest has a `[workspace]` table.**
Cargo walks up, finds the parent workspace and stops with "current package believes it's in a workspace when it's not", before any dependency is looked at.
Fix: end the generated `Cargo.toml` with an empty `[workspace]` table (as `scratch_manifest` does); `[patch]` still applies.

---

## Boards & Flashing

**`board info`, `board device-id` and `board detect` cannot see an ESP8266: espflash 3.0.0 dropped it (esp-rs/espflash#576).**
All three run `espflash board-info`, which fails with `espflash::chip_detect_error` and "unrecognized magic value: 0xfff0c101", the ESP8266's magic.
The error lists the supported chips and suggests a hard reset, which does not help.
Fix: read an ESP8266 with esptool, e.g. `just board-info` in rustyfarian-obegrensad (`uvx esptool flash-id`).

---

## Test Infrastructure

**`tests/bench_config/live.rs` skips a consumer repo whose sibling checkout is absent, so CI never sees a consumer's new `bench/*.toml` keys.**
The network repo started using the hub step keys `power`, `power_off_s`, `data` and `current`; `list` then failed for it while `just verify` stayed green in CI and in bare clones.
Fix: pin every new consumer schema case in a committed fixture (as `tests/fixtures/network-hub/` does), and compare the Python loader's `known` step keys with `KNOWN` in `src/bench_config/step.rs` before a release.

**A test that reuses a directory under `target/tmp` across runs passes locally and fails in CI.**
The family CI caches `target/` and prunes it before saving, so a later run finds the directory half there; the real-cargo canary tests then hit `--keep`'s "not an earlier scratch crate" refusal, all four within 0.01 s.
Fix: create a fresh directory per run with `tempfile::Builder::tempdir_in(env!("CARGO_TARGET_TMPDIR"))` (as `tests/wave_real_cargo.rs` does), never a fixed name.

**`tempfile::Builder::tempdir()` creates the directory with mode `0o777` minus the umask, so it is `0755` under the usual umask `022`, not private.**
A test asserting `0o700` passes on a machine with umask `077` (the maintainer's) and fails for anyone on `022`, so `just verify` stays green while the private-directory contract is broken.
Fix: set `Builder::permissions(Permissions::from_mode(0o700))`, which applies the mode at creation, and run any mode test with the child's umask forced to `022`.

**ureq 3 sends a bodiless write (`builder.body(())`) as `Transfer-Encoding: chunked`, so a fake server that only reads `Content-Length` breaks the next request on the same `Client`.**
The fake read the `0\r\n` terminator as the next request line and dropped the socket without a TLS `close_notify`.
After a `Content-Length: 0` answer ureq pools the connection, and its non-blocking probe passes before the close lands, so the next `GET` failed about half the time under load with "peer closed connection without sending TLS close_notify".
An answer with an unread body forces a fresh connection, which hides the bug.
Fix: `read_request` in `tests/support/tls_fake.rs` parses chunked request bodies; a fake answer may then have an empty body.

---

## Child Processes

**Killing a child does not end its piped stdout and stderr: a grandchild that inherited them keeps them open, so joined reader threads block past any timeout.**
`child.kill()` and `wait()` reap only the direct child; a pinentry or gpg-agent that gopass started holds the write ends, and EOF never arrives.
With the readers in `std::thread::scope`, the scope joins them, and the 60 s insert limit became an indefinite hang after the server had already issued the token.
Fix: detached reader threads that feed a channel, and a return after kill and reap plus a bounded `READER_GRACE` (`run_core` in `src/targets.rs`); test it with `sh -c 'sleep 30 & sleep 30'` and a 200 ms limit.
