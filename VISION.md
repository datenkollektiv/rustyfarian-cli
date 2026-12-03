# Project Vision

## North Star

One versioned Rust command gives every rustyfarian repo the same safe bench and host tooling, so glue is fixed in one place and no consumer needs Python to run a bench check.

## Long-Term Goals

- **Replace the Python bench client.**
  `list`, `detect`, `run` and `submit` move to the Rust binary and keep the existing contract: the `bench.toml` schema (with `bench.local.toml` and `usb_id`/`usb_ids`/`usb_serial`), the `results.jsonl` format, the `serve` HTTP API with bearer-token auth, and the flags consumers call today.
- **Never flash the wrong board.**
  A board is picked by MAC, chip and USB VID:PID before any port is opened, locally and on the bench host, without the client naming the board.
- **Keep one copy of the family glue.**
  Drifted scripts (`doctor.sh`, `host-target.sh`, `bench-remote-env.sh`, `save-image`, `bench-build`, `bench-flash`, `pi-submit`) become subcommands, called from a fixed set of family just recipes; further capabilities are added when a repo asks for them.
- **Install without a language runtime.**
  A consumer gets the tool as a release binary, not through a Python/uv setup pinned to a bench version.
- **Learn how to write a CLI in Rust.**
  The learning goal is the craft of a command-line tool (subcommands, configuration, error messages, exit codes, testing and distribution), not the Rust language as such; it is an explicit goal, not a side effect.
  So the tool is built on proven crates, with little code of our own, and `espflash` stays a subprocess.

## Target Beneficiaries

- The maintainer of the rustyfarian repos, who today fixes the same glue in up to 12 copies.
- The five bench consumer repos: rustyfarian-ws2812, -peripherals, -knob, -network and -power.
- Anyone running a bench check from a consumer repo, local or remote, including agents in a devcontainer.

## Non-Goals

- **Replacing just.**
  Justfiles stay the entry point in every repo; `build`, `fmt`, `clippy`, `test` and `verify` stay plain cargo calls.
- **The Pi-side `serve` API and kiosk.**
  They stay Python in rustyfarian-bench; this tool is a client of that API and never the server.
- **Bench host provisioning.**
  Ansible roles, `pi-provision` and `pi-upgrade` stay in `rustyfarian-bench/deploy`.
- **Convention checking.**
  Checking a repo against the family conventions stays with rustyfarian-ci and the family-resemblance skill.
  The one exception is the wave version gate (`wave check`, `wave canary`; ADR-012): the rules and wave files stay in rustyfarian-ci.
- **Rewriting existing crates or tools.**
  If a proven crate or binary does the job, the tool uses it.

## Success Signals

- All five bench consumers call the Rust binary, and none needs Python/uv to run a bench check (the headline signal).
- A first proof of concept runs a thin slice of the client against one consumer's unchanged `bench.toml`.
- `doctor.sh`, `host-target.sh` and `bench-remote-env.sh` exist once, in the tool, and in no consumer repo.
- No bench run flashes a board that does not match its MAC, chip and USB ID.

## Open Questions

- **Distribution:** answered by ADR-006: a public repo with tagged `cargo install --git`; prebuilt binaries are its stage 2.
- **Secrets and probe:** does the tool absorb SOPS secrets handling and the remote `doctor` probe? (Partly answered for the fleet client by ADR-004: environment, then a no-echo prompt; no SOPS.)
- **Host-side board pinning:** the bench host owning its boards' MACs needs a change in the Python `serve`, which is a non-goal here; which repo carries that work?
- **The Python client:** once the consumers have moved, are `list`, `detect`, `run` and `submit` removed from rustyfarian-bench?

## Vision History

- 2026-11-22 — Vision created from the rewrite seed in rustyfarian-bench: scope widened from a bench rewrite to a family tool, and narrowed to the client side, with `serve`, kiosk and provisioning staying Python; the learning goal was sharpened from "learn Rust" to "learn how to write a CLI in Rust".
- 2026-12-03 — The "Convention checking" non-goal was narrowed: the wave version gate moved into the tool (ADR-012).
