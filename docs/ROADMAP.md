# Roadmap

*Last updated: November 2026*

Seeded from `VISION.md` (created 2026-11-22): the first milestone is a thin proof of concept against one consumer's unchanged `bench.toml`, then the full Python client, then the family glue.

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

    Ready     : host ramdisk subcommands (feature-doc)
              : bench.toml + bench.local.toml loading with contract tests (feature-doc)
              : list proof of concept against rustyfarian-power (feature-doc)
              : board flash v3 and board build for rustyfarian-power (feature-doc)
              : board monitor --interactive (feature-doc)
              : fleet operator commands over TLS (feature-doc)
              : publish to GitHub with tagged cargo install --git (ADR-006)
              : board save-image for the remote bench (feature-doc)
              : submit to serve with bearer-token auth, ahead of detect (feature-doc)

    Mid term  : detect with MAC, chip and USB VID:PID board selection
              : run via espflash subprocess (after detect)
              : results.jsonl writer with format contract tests

    Long term : doctor and bench-remote-env subcommands
              : Release binaries for CI and the bench host (ADR-006 stage 2)
              : Move the five bench consumers off Python
```
