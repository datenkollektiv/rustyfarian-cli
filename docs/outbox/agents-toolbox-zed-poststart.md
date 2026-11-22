# agents-toolbox: golden cage `postStartCommand` fails in Zed

**Target:** agents-toolbox `devcontainer/` template (seen at template 1.4.1).
**Found:** 2026-11-22 in rustyfarian-cli, Zed 1.29.3.

## Symptom

Zed logs a sudo usage text from `dev_container::docker`, then `DevContainerUpFailed("Failed with nested error: DevContainerScriptsFailed")`.

## Root cause

Zed bug: the string form of a lifecycle command becomes `["/bin/sh", "-c", <string>]` (`crates/dev_container/src/devcontainer_json.rs`).
`run_docker_exec` (`crates/dev_container/src/docker.rs`) joins that with unquoted spaces into an outer `sh -c`.
The inner shell gets only `sudo` as its script, with no arguments.
Reproduced with `docker exec -u node <container> sh -c sudo /usr/local/bin/init-firewall.sh`.

## Proposed template change

- Add a baked, root-owned `post-start.sh` that runs `sudo /usr/local/bin/init-firewall.sh && install-plugins.sh`.
- Set `"postStartCommand": "post-start.sh"`; a single word survives Zed's double wrapping and still works in VS Code and the devcontainers CLI.
- Keep the sudoers pin unchanged; `init-firewall.sh` is still called with no arguments.
- Do not use the array or object form: the array is joined the same way, and object entries run in no fixed order.

## Also

Report the unquoted join to zed-industries/zed.

## Status

- 2026-11-22: applied locally in rustyfarian-cli `.devcontainer/` and tested; `/refresh-agents` will overwrite it until the template carries the fix.
- 2026-11-22: a handoff prompt for the agents-toolbox session was written; it was a scratch file and is not kept.
- 2026-11-23: template 1.5.0 still lacks it; re-applied after `/refresh-agents`. `post-start.sh` now also runs `cage-signing on-start` (1.5.0 chains it last), so the proposed wrapper should too.
