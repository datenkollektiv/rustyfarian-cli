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
