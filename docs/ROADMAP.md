# Roadmap

*Last updated: December 2026*

v0.1.0 shipped `list`, `submit`, the `board` and `host` commands and the fleet client (see `CHANGELOG.md`).
Next: `detect`, `run` and the `results.jsonl` writer, so a consumer can run local checks without the Python client, then the first consumer migration.

```mermaid
%%{init: {
  "theme": "base",
  "themeVariables": {
    "cScale0": "#e8f5e9",
    "cScaleLabel0": "#2e7d32",
    "cScale1": "#c8f7c5",
    "cScaleLabel1": "#1b5e20",
    "cScale2": "#fff3cd",
    "cScaleLabel2": "#7a5a00",
    "cScale3": "#e3f2fd",
    "cScaleLabel3": "#0d47a1"
  }
}}%%

timeline
    title rustyfarian-cli Roadmap

    Ready     : detect with MAC, chip and USB VID:PID board selection (feature-doc) (done v0.2.0)
              : results.jsonl writer with format contract tests (feature-doc)
              : run in four slices (feature-doc) (after detect and the writer)
              : wave check and canary, ported from rustyfarian-ci (ADR-012, feature-doc) (done v0.2.0)
              : fleet actions, a device's actions and one action's status history (feature-doc) (done v0.2.0)
              : fleet rollouts and fleet cancel (feature-doc, ADR-008 amendment) (done v0.3.0)
              : fleet targets --gopass, token into gopass only (feature-doc) (done v0.3.1)

    Near term : doctor and bench-remote-env subcommands
              : Outside-user hygiene: completions, man page, --json on reads, client table, CONTRIBUTING
              : First consumer migration off the Python client (after run)

    Mid term  : Release binaries for CI and the bench host (ADR-009)
              : fleet behind a default-on cargo feature (ADR proposal)

    Long term : Move all five bench consumers off Python
```
