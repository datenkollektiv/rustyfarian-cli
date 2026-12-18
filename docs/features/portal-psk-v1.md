---
gate: none
desk-work: available
---

# Feature: portal psk v1

`portal psk` gives one board its own setup-portal password: a fresh random PSK, stored for the fleet in a sops-encrypted store and written to the board's `portal_psk` partition over USB.
It replaces `scripts/portal-psk.sh` in rustyfarian-rgb-clock and is the first writer for the midway consumer, whose fleet image keeps the portal closed without a valid record.
Ad-hoc work with no roadmap item (maintainer decision 2026-12-18).
The store and its secrets follow [ADR-014](../adr/014-portal-psk-store.md).

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| The PSK is 24 alphanumeric characters from `getrandom`, generated and encoded in-process | No encoder binary, no pipe between tools; about 143 bits | Building the consumer's `psk_record` example with cargo |
| The 76-byte `RCPK` record encoder is a copy, with a provenance line and golden bytes in a test | The consumers' firmware crates are not host dependencies; the golden bytes catch drift | Waiting for the record to move to rustyfarian-network |
| `--partition-table <CSV>` (default `partitions.csv`) names the local table | One flag name with `board erase-parts`; the midway consumer's fleet table has another file name | A new `--partitions` flag |
| The write offset comes from the `portal_psk` row, which must have size `0x1000` | The sector cannot drift from the table | A fixed offset in the CLI |
| The board's own table at `0x8000` must have `portal_psk` at the same offset and size | A board flashed with another layout would get the record in the wrong place | Trusting the local table alone |
| `--no-board-table` skips that check | esp-hal images read a fixed offset and carry no table | A tier argument |
| `--chip` is required | espflash then refuses a board with another chip, as for `erase-parts` | Writing to whatever board answers |
| The store entry is keyed by the board's full MAC | Two boards can share a device id | Keying by device id |
| `--prefix` and `--id-mac <base\|softap>` build the device id, kept in the entry as a label | rustyfarian-rgb-clock adds one to the last MAC byte (the default); the midway consumer uses the base MAC unchanged | Reusing `board device-id` as is, which mislabels the midway consumer's boards |
| `--store <FILE>` (default `shared-secrets/portal-psk.yaml`), rgb-clock's YAML layout | rgb-clock keeps its existing store; sops picks the format from the extension | A second, JSON layout |
| The new password is stored as `pending_password` before the write and becomes `ap_password` only after the read-back matches | A failed write leaves whichever password the board holds on file | Storing after the write |
| A leftover `pending_password` is reconciled with the board's sector on the next run | It is either on the board or nowhere | Dropping it unseen |
| A failed sops decrypt is an error; only an absent key means "no pending password" | The script treated any failure as absent and could overwrite a password the board holds | Porting the script's check |
| One run at a time per store: a pid file hard-linked to `<store>.lock`, never removed by another run | The script's lock; no MSRV change | The std file lock, which needs Rust 1.89 |
| The MAC is read again before reconciling, before the write and before promotion | A board swapped mid-run never gets a password filed under another board's entry | Pinning the port only |
| `--dry-run` does the local checks and the port choice, then prints the steps | Reading the board resets it; the store stays untouched | A dry run that reads the board |

## Constraints
- Exit codes: 0 written, read back and stored; 1 refused, no usable pending password on file; 2 usage; 3 a usable pending password is on file and the next run reconciles it.
- Exit 3 is defined by state: any failure while a usable `pending_password` is on file, this run's or an earlier run's that reconciliation has read, exits 3.
- Failures before reconciliation reads the store exit 1, even with a leftover on disk.
- A corrupt password of this board (`pending_password` or `ap_password` that does not parse as a portal password, or a pending one that does not encode) exits 1: the next run cannot reconcile until it is corrected.
- The exit code of espflash or sops is never passed through.
- The PSK never reaches argv, an environment variable, stdout, stderr or a log (ADR-014).
- The store must be git-ignored when it lies in a git work tree, and must be a regular file, not a symlink; it is mode 600 after every write.
- The store's directory must be owned by you and not group- or world-writable (checked before any board contact, also in `--dry-run`; a missing one is created mode 700); the chmod after a sops write opens the store with `O_NOFOLLOW` and acts on the handle; ancestors of that directory are not checked (ADR-014).
- The `portal_psk` row of the local table and of the board's table goes through the same checks as `board erase-parts`: explicit numbers, non-zero size, offset and size on 4 KiB boundaries, end within 32 bits; the local size must also be exactly `0x1000`.
- The lock is removed only while it is still this run's inode.
- The sector and the read-back files are the only clear-text copies on disk: mode 600 in a private temp directory, removed on exit, Ctrl-C, SIGTERM and SIGHUP.
  A second signal, a kill or a power cut leaves them until the next run sweeps directories older than an hour; the store lock is then removed by hand.
- A usable leftover counts from the moment reconciliation has read it, until its `sops unset` succeeds; this run's own password counts from the moment `sops set` of `pending_password` has succeeded, so a failed chmod or read-back after that write still exits 3, and a failed `sops set` of it exits 1.
- The failed-chmod path is tested on macOS only (`chflags uchg` on the store); on Linux the test skips, because `chattr +i` needs root.
- Only `sops` sees the SOPS age key variables; every other child has them removed (ADR-015).
- `PORTAL_PSK` is not read by this command.
- Tests never touch a board or a real store: a fake `espflash` over a board directory and a fake `sops` on PATH; one gated test runs real `sops` with a throwaway age identity.

## Open Questions
- [ ] Real-device run on the midway consumer's `c3-dice`: the write, the read-back, and the fleet image opening its setup access point.
- [ ] Real-device run on a rustyfarian-rgb-clock board with its existing store, on both tiers.
- [ ] `portal open --psk` reading the passphrase from the store by MAC: a later slice, with its own ADR change.
- [ ] The real-sops test skips itself when `sops` or `age-keygen` is missing; should CI install them?

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-12-18 — Feature doc created from the approved plan; request `rustyfarian-cli-portal-psk-v1` accepted with `--partitions` reshaped to `--partition-table` and `--id-mac` added
- 2026-12-18 — Implemented with fake-tool behaviour tests and one real-sops round trip; three reviews, five findings applied; `just verify` green; no real board yet
- 2026-12-22 — Review fixes: exit 3 is defined by state (a usable leftover `pending_password` counts; a corrupt pending or ap password stays exit 1); the private temp directory is created mode 700 explicitly, and the mode test forces umask 022
- 2026-12-22 — Decision: the pending flag goes up as soon as sops has written `pending_password`, before a failed chmod can end the run; the SOPS age key variables are stripped from every child but `sops` (ADR-015)
- 2026-12-22 — Decision: a store whose directory is not yours or is group- or world-writable is refused (sops takes a path only, so the directory is the defence against a swap); the chmod follows no symlink; lock removal checks the inode; both partition tables are checked with `partitions::resolve`, so an unaligned or out-of-range offset never reaches espflash
