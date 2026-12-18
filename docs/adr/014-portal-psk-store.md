# ADR-014: The portal PSK store is a sops file the CLI writes

## Status
Accepted; amends ADR-013, whose "never from files; no SOPS" rule stays in force for `portal open` and `portal submit`

## Context
`portal psk` gives a board its own setup-portal password and must keep it on file for the fleet (`docs/features/portal-psk-v1.md`).
ADR-013 deferred this: its secrets come from the environment or a prompt, never from a file, and it named SOPS as work for `portal psk`.
A generated password cannot follow that rule: nobody has typed it, so it exists only where the tool puts it.
rustyfarian-rgb-clock already keeps these passwords in a sops-encrypted YAML file keyed by the board's full MAC, written by its `scripts/portal-psk.sh`.
`espflash write-bin` takes the data as a file, so the record has to exist on disk for the length of the write.

## Decision
- **Store:** a sops-encrypted file, by default `shared-secrets/portal-psk.yaml`, in the layout rustyfarian-rgb-clock uses: one entry per full MAC with `device_id`, `ap_password` and, during a rotation, `pending_password`.
  - The consumer's own sops rules decide the recipients and which fields are encrypted; the CLI holds no key and no rule.
  - The file must be git-ignored when it lies in a git work tree, a regular file and not a symlink, and is mode 600 after every write.
  - **The store's directory must be private to its owner:** owned by the current user and not writable by group or others, else the run refuses before it contacts the board, also with `--dry-run`.
    sops opens the store by path, so nothing can pin the file between our check and its open; the defence is that no other user can create, rename or replace entries in that directory.
    A missing directory is created mode 700.
    Only the store's own directory is checked; its ancestors are out of scope, as is the same user's other processes.
    A symlinked store directory is judged by its target, which is the directory sops opens; retargeting the link needs write access to an unchecked ancestor.
    Only the mode bits count; ACLs and file flags are not considered.
  - The chmod after every sops write opens the store with `O_NOFOLLOW` and sets the mode on the open handle, so a store swapped for a symlink is caught rather than followed.
  - The lock is removed only while `<store>.lock` is still the inode this run created; a lock somebody replaced is left alone.
    POSIX has no "unlink this name only if it is this inode", so a window remains; the private directory limits it to the owner.
- **sops as a subprocess**, like espflash: `sops set --value-stdin`, `sops unset`, `sops --encrypt --in-place` and `sops decrypt --output-type json`.
  - A value goes to sops on stdin only; the index argument holds the MAC and the field name.
  - Decrypted text is read from a pipe and parsed as untyped JSON, so a parse error cannot quote a value.
  - A failed decrypt is an error; only a key absent from the decrypted document counts as absent.
- **No leaks:** the PSK never reaches argv, an environment variable, stdout, stderr or a log.
  - It is generated and encoded in-process and held in a type with a redacting `Debug` and no `Display`.
  - Children are made by `proc::command`, with stdin set explicitly.
  - Output captured from sops or espflash is shown only with the new, the pending and the stored password replaced by `***`.
  - `PORTAL_PSK` is not read by `portal psk`.
- **Accepted exception:** the 4096-byte sector and the sectors read back from the board lie in clear text in a private temp directory (directory 700, files 600) while the command runs.
  - They are removed on exit, Ctrl-C, SIGTERM and SIGHUP.
  - A second signal, a kill or a power cut leaves them; the next run removes such directories once they are older than an hour.

## Consequences
- `portal psk` needs `sops` on PATH and a working key for the store; the other portal commands do not.
- The password exists in three places: the encrypted store, the board, and the temp directory during the run.
- A store shared by several operators needs each of them as a sops recipient; that stays with the consumer repo.
- Decrypting the whole document brings every board's password into the process's memory for a moment.
- `portal open --psk` could later read its passphrase from this store; that needs its own change to ADR-013.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| Print the PSK once for the operator to file | No store, no sops | The password crosses the terminal and a scrollback; filing it is manual | A password nobody has on file is worse than no write |
| A store format of the CLI's own with a Rust age crate | No `sops` binary | A second encrypted format next to the family's sops convention; new crypto dependencies | The consumers already manage sops keys and rules |
| `sops decrypt --extract` per field | Only one value in memory | Cannot tell an absent key from a failed decrypt | That gap could overwrite a password the board holds |
| Keep it a script in each consumer | Nothing to build | Two copies today, and the script's reconcile gap in each | The CLI exists to hold family glue once |
