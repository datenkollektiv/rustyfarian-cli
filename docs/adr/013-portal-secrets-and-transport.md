# ADR-013: Portal secrets and the plain-http portal transport

## Status
Accepted; extends the credential rule of ADR-004 (scoped to the fleet client) to the portal commands.
Amended by ADR-014 for `portal psk` only, which keeps a generated password in a sops file

## Context
`portal open` joins a device's setup access point and `portal submit` posts its setup form (`docs/features/provisioning-commands-v1.md`).
They handle four secrets: the access point's Wi-Fi passphrase, the Wi-Fi password, the MQTT password and the DDI token.
ADR-004 set the credential rule for the fleet client only: env or a no-echo prompt, never argv, flags or files.
The portal serves plain http on the device's own address (default `http://192.168.4.1`); it has no certificate, so ADR-007's TLS rules cannot apply.
The consumer scripts these commands replace used `curl` and read secrets from env or a prompt.

## Decision
- **Secrets:** `PORTAL_PSK`, `PORTAL_WIFI_PASS`, `PORTAL_MQTT_PASS` and `PORTAL_DDI_TOKEN`.
  - A variable that is set, even empty, wins; else a no-echo prompt on `/dev/tty` via `rpassword` (`ui::prompt_secret`).
  - No terminal, or a non-unix host, is an error that names the variable.
  - Never from flags or files; no SOPS.
  - A secret is asked only when the portal's form has its field.
- **Child processes:** `proc::command` strips the four variables from every child, as it does the fleet credentials.
- **No leaks:** no secret in an error chain, `Debug` output, stdout or stderr.
  - Structs holding secrets have a hand-written, redacting `Debug`.
  - ureq errors are wrapped with the host and the error class only, never a body.
  - A 400 body is shown through `bench_http::safe`, with every submitted secret replaced by `***`: as sent, urlencoded (`+` or `%20` for a space), and as the page's HTML-decoded text.
    A password inside `--mqtt-uri` (`mqtt://user:pass@host`) counts as a secret, and the pre-post stderr line shows that userinfo as `***`.
    Other encodings, such as numeric HTML entities, are not scrubbed.
  - Secret strings are held only in the redacting `Secrets` holder, to scrub the portal's answer, and are dropped when `submit` returns; no `zeroize` dependency.
    Note (2026-12-27): `zeroize` is now a dependency for the fleet device token (`fleet targets --gopass`), best effort; the portal secrets are unchanged.
- **Accepted exception:** the Wi-Fi passphrase goes on the argv of `networksetup -setairportnetwork` or `nmcli device wifi connect`, so it is visible in `ps` for that tool's lifetime.
  The scripts joined the same way; the help documents the exception.
  The CLI never prints that argv, and `networksetup` output is shown scrubbed, the passphrase replaced by `***`.
- **Scoped transport exception:** plain `http://` to an IPv4 literal that is private (10/8, 172.16/12, 192.168/16), link-local (169.254/16) or loopback (127/8, for tests).
  - No DNS names, no https, no user info, no path other than `/`; anything else is a usage error before any request.
  - A plain ureq `Agent` without TLS: proxy disabled, no redirects, `http_status_as_error(false)`, short timeouts, GET bodies capped at 1 MiB.
  - The TLS agent of `bench_http.rs` is not reused.
  - The exception covers only the portal commands; fleet and bench transport stay as in ADR-007 and ADR-010.

## Consequences
- The portal commands follow one secret rule with the fleet client, so a reviewer checks one pattern.
- Secrets cross the access point's link in clear text; the passphrase-protected access point is the only protection, as with the scripts.
- The passphrase is briefly visible in `ps` on the operator's machine.
- The prompt is unix-only; elsewhere the secrets must come from env.
- Env secrets are visible to the user's other processes for the CLI's lifetime, the trade-off ADR-004 accepted.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| Prompt only | Nothing in env | just recipes and repeat runs cannot pass a value | Env first matches the fleet rule and the scripts |
| Shell out to `curl` | Scripts' behaviour, no HTTP code | Form body in argv or a temp file, `curl` required, output parsing | Secrets on argv; ADR-004 refused `curl` for the same reason |
| Secrets from SOPS | Secrets at rest, one source | A secret store the tool must manage; one writer, so it belongs with `portal psk` | Deferred with `portal psk` to a later request |
| Allow any http host | Simpler | Secrets in clear text across any network, DNS spoofing | Refused: private, link-local or loopback IPv4 literals only |
