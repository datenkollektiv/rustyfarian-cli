# ADR-001: CLI crate choices and exit-code convention

## Status
Accepted

## Context
The crate skeleton needs an argument parser, an error-handling approach, an exit-code convention and a way to test the binary.
`VISION.md` asks for proven crates and little own code.
The Python reference client was not reachable when this was decided, so its flags and exit codes could not be compared.

## Decision
- Parse arguments with `clap` 4 using the derive API.
- Handle errors with `anyhow::Result` behind `fn main() -> ExitCode`.
- `main` prints `error: {err:#}` once on stderr, so context chains read on one line.
- Exit codes: 0 success, 1 runtime failure, 2 usage error.
- Exit 2 comes from clap itself via `Cli::parse()`, including a missing subcommand (`arg_required_else_help`).
- Test with `Cli::command().debug_assert()` and `assert_cmd` integration tests that assert exit codes and stderr substrings.
- Ported commands write stdout with `writeln!` and treat `BrokenPipe` as success, so `| head` never panics.

### Provisional contracts
These are visible to consumers but may change when the Python client is ported:
- The stub message `<cmd> is not implemented yet`, which disappears per command as it is ported.
- Exit 1 for every runtime failure, until the Python client's codes are checked.
- The subcommand names `list`, `detect`, `run` and `submit`.
- The binary name `rustyfarian-cli`, which is final once a just recipe calls it.

## Consequences
- No own error types until a caller must match on an error kind; `thiserror` can be added then.
- `fn main() -> Result` and `process::exit` are not used, so the message format and destructors stay under control.
- Recipes can rely on zero vs non-zero, and on 2 meaning "called wrong".
- The crate is `publish = false` until the distribution ADR decides otherwise; the licence is settled in ADR-002.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| clap builder API | No proc macros | More own code | Derive is the idiomatic learning path |
| argh | Small, fast compile | Weaker help and errors | Less proven for a family tool |
| thiserror enum now | Typed errors, explicit codes | Code with no caller yet | Premature |
| miette | Rich diagnostics | Heavier, opinionated output | Not needed for a bench client |
| sysexits.h codes | Finer distinctions | Recipes must learn them | Nobody branches on them yet |
