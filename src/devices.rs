//! `fleet devices`: the fleet's devices as a table, once or refreshed with `--watch`, or as the
//! fleet backend's own JSON view with `--json`.
//!
//! The table and `--details` use standard hawkBit Management routes only: `GET /rest/v1/targets` for the lean table, plus
//! `/targets/{id}/attributes`, `/installedDS` and `/actions` per device under `--details`.
//! Everything the server sends is untrusted text and goes through `cell` before it reaches a
//! terminal.

use std::collections::HashSet;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::fleet::text::{cell, grid, opt_cell, terminal_safe_json, utc};
use crate::fleet::view::{Fields, parse_json};
use crate::fleet::{Access, Client, FleetError, Page, Request, encode_path_segment};

const EMPTY: &str = "-";
const CLEAR_SCREEN: &[u8] = b"\x1b[H\x1b[2J";
/// Column caps, in characters after escaping.
const ID_MAX: usize = 48;
const UPDATE_MAX: usize = 16;

/// Optional fields of the lab backend's target view; a real hawkBit sends none of them.
/// The names live here only, so a rename on the server side is a one-line change.
const F_HEALTH: &str = "fleetHealth";
const F_HEALTH_REASON: &str = "fleetHealthReason";
const F_LAST_FEEDBACK: &str = "fleetLastFeedbackAt";
const F_LAST_KNOWN: &str = "fleetLastKnownInstalledVersion";
const F_CLOSING_CODE: &str = "fleetClosingCode";

/// The `--details` columns and their caps (characters after escaping).
const DETAIL_HEADER: [&str; 10] = [
    "ID",
    "CHIP",
    "INSTALLED",
    "REPORTED",
    "MISMATCH",
    "HEALTH",
    "REASON",
    "LAST POLL",
    "LAST FEEDBACK",
    "LAST ACTION",
];
/// Column caps, in the same order as `DETAIL_HEADER`; `detail_cells` indexes it by position.
const DETAIL_MAX: [usize; 10] = [40, 16, 32, 20, 8, 21, 72, 20, 20, 28];

/// The fleet backend's device view (ADR-008 lifts the standard-routes rule for `--json`).
const FLEET_DEVICES_PATH: &str = "/rest/v1/fleet/devices";

/// The closed set of `health` wire names of the fleet backend's device view.
const HEALTHS: [&str; 8] = [
    "never_polled",
    "stale",
    "silent",
    "rolled_back",
    "failed",
    "offered_not_retrieved",
    "pending",
    "ok",
];

pub struct DevicesArgs {
    pub json: bool,
    pub mgmt_url: Option<String>,
    pub watch: Option<u16>,
    pub details: bool,
}

// ---- rows -----------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeviceRow {
    id: String,
    /// hawkBit `updateStatus`.
    update: Option<String>,
    /// `lastControllerRequestAt`, epoch milliseconds.
    last_poll_ms: Option<i64>,
    /// `fleetHealth`, any text.
    health: Option<String>,
    /// `fleetHealthReason`.
    health_reason: Option<String>,
    /// `fleetLastFeedbackAt`, epoch milliseconds.
    last_feedback_ms: Option<i64>,
    /// `fleetLastKnownInstalledVersion`.
    last_known: Option<String>,
    /// `pollStatus.nextExpectedRequestAt - lastRequestAt`, only when positive.
    poll_ms: Option<i64>,
    /// `None` without `--details`, or when the device vanished between the list and the lookups.
    details: Option<Details>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Details {
    chip: Option<String>,
    installed: Option<String>,
    reported: Option<String>,
    last_action: Option<String>,
}

/// One page of `GET /rest/v1/targets` (`content`, `total`, `size`).
fn parse_targets_page(body: &str) -> Result<Page<DeviceRow>, String> {
    let json: Value = serde_json::from_str(body).map_err(|_| "the answer is not valid JSON")?;
    let content = json["content"]
        .as_array()
        .ok_or("the answer has no \"content\" list")?;
    let mut items = Vec::with_capacity(content.len());
    for (i, t) in content.iter().enumerate() {
        let id = t["controllerId"]
            .as_str()
            .ok_or_else(|| format!("target {} of the page has no \"controllerId\"", i + 1))?;
        items.push(DeviceRow {
            id: id.to_string(),
            update: t["updateStatus"].as_str().map(str::to_string),
            last_poll_ms: t["lastControllerRequestAt"].as_i64(),
            health: t[F_HEALTH].as_str().map(str::to_string),
            health_reason: t[F_HEALTH_REASON].as_str().map(str::to_string),
            last_feedback_ms: t[F_LAST_FEEDBACK].as_i64(),
            last_known: t[F_LAST_KNOWN].as_str().map(str::to_string),
            poll_ms: poll_interval_ms(&t["pollStatus"]),
            details: None,
        });
    }
    Ok(Page {
        count: content.len(),
        total: json["total"].as_u64(),
        first: content.first().cloned(),
        items,
    })
}

/// The positive gap between `lastRequestAt` and `nextExpectedRequestAt` of a `pollStatus`.
fn poll_interval_ms(poll_status: &Value) -> Option<i64> {
    let last = poll_status["lastRequestAt"].as_i64()?;
    let next = poll_status["nextExpectedRequestAt"].as_i64()?;
    next.checked_sub(last).filter(|d| *d > 0)
}

/// A server that repeats a target must not show it twice; server order is kept.
fn dedup_by_id(rows: Vec<DeviceRow>) -> Vec<DeviceRow> {
    let mut seen = HashSet::new();
    rows.into_iter()
        .filter(|r| seen.insert(r.id.clone()))
        .collect()
}

/// The rows and the `Date` header of the first page's answer.
fn fetch_rows(client: &Client) -> Result<(Vec<DeviceRow>, Option<String>), FleetError> {
    client
        .paged_dated(
            "/rest/v1/targets",
            ("target", "targets"),
            parse_targets_page,
        )
        .map(|(rows, date)| (dedup_by_id(rows), date))
}

// ---- per-device lookups (never print) -------------------------------------------------------

enum Lookup {
    /// 404: the device is gone.
    Gone,
    /// 204: nothing there.
    Empty,
    Json(Value),
}

fn lookup(client: &Client, path: &str) -> Result<Lookup, FleetError> {
    let (status, body) = client.get(path)?;
    match status {
        404 => Ok(Lookup::Gone),
        204 => Ok(Lookup::Empty),
        _ => {
            client.check_status(path, status)?;
            serde_json::from_str(&body).map(Lookup::Json).map_err(|_| {
                FleetError::Request(format!("GET {path}: the answer is not valid JSON"))
            })
        }
    }
}

/// An id that cannot be one path segment: empty, or a dot segment a server would resolve
/// to another route. Ids come from the server here and are not validated.
fn is_unaddressable(id: &str) -> bool {
    matches!(id, "" | "." | "..")
}

/// `Ok(None)` when any lookup answers 404: the device was deleted since the list was read.
/// Also `Ok(None)`, without a request, for an id that cannot be addressed.
fn fetch_details(client: &Client, id: &str) -> Result<Option<Details>, FleetError> {
    if is_unaddressable(id) {
        return Ok(None);
    }
    let base = format!("/rest/v1/targets/{}", encode_path_segment(id));
    let attributes = match lookup(client, &format!("{base}/attributes"))? {
        Lookup::Gone => return Ok(None),
        Lookup::Empty => Value::Null,
        Lookup::Json(v) => v,
    };
    let installed = match lookup(client, &format!("{base}/installedDS"))? {
        Lookup::Gone => return Ok(None),
        Lookup::Empty => None,
        Lookup::Json(v) => v["version"].as_str().map(str::to_string),
    };
    let last_action = match lookup(client, &format!("{base}/actions?offset=0&limit=1"))? {
        Lookup::Gone => return Ok(None),
        Lookup::Empty => None,
        Lookup::Json(v) => action_text(&v["content"][0]),
    };
    Ok(Some(Details {
        chip: attributes["chip"].as_str().map(str::to_string),
        installed,
        reported: attributes["version"].as_str().map(str::to_string),
        last_action,
    }))
}

/// The status code of an action: `fleetClosingCode` when that key is present (an integer is
/// shown; `null` or any other type shows none, since the server has spoken and `lastStatusCode`
/// may be stale), else `lastStatusCode` when it is an integer.
pub(crate) fn closing_code(action: &Value) -> Option<i64> {
    match action.get(F_CLOSING_CODE) {
        Some(closing) => closing.as_i64(),
        None => action["lastStatusCode"].as_i64(),
    }
}

/// `<id> <status>` and, when the action carries one, a status code: `3 finished 200`.
/// The code is `fleetClosingCode` when that key is present (an integer is shown; `null` or any
/// other type shows none, since the server has spoken and `lastStatusCode` may be stale), else
/// `lastStatusCode` when it is an integer. An action without an id shows the status alone.
fn action_text(action: &Value) -> Option<String> {
    let status = action["status"].as_str()?;
    let id = match &action["id"] {
        Value::Number(n) => n.as_i64().map(|n| n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let mut text = id
        .map(|i| format!("{i} {status}"))
        .unwrap_or_else(|| status.to_string());
    if let Some(code) = closing_code(action) {
        text.push_str(&format!(" {code}"));
    }
    Some(text)
}

// ---- text -----------------------------------------------------------------------------------

/// Howard Hinnant's `days_from_civil`: days since the epoch of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// An HTTP `Date` header in IMF-fixdate (`Sun, 22 Nov 2026 10:15:30 GMT`) as epoch
/// milliseconds. The obsolete RFC 850 and asctime forms, and anything malformed, are `None`;
/// the caller then falls back to this machine's clock. The weekday is not checked; the day
/// must exist in that month.
fn parse_http_date(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    fn num(s: &str, digits: usize) -> Option<i64> {
        if s.len() != digits || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }
    let tokens: Vec<&str> = s.split(' ').collect();
    let [weekday, day, month, year, time, zone] = tokens[..] else {
        return None;
    };
    if !weekday.ends_with(',') || zone != "GMT" {
        return None;
    }
    let day = num(day, 2)?;
    let month = i64::try_from(MONTHS.iter().position(|m| *m == month)?).ok()? + 1;
    let year = num(year, 4)?;
    let clock: Vec<&str> = time.split(':').collect();
    let [h, m, sec] = clock[..] else {
        return None;
    };
    let (h, m, sec) = (num(h, 2)?, num(m, 2)?, num(sec, 2)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !(1..=month_days).contains(&day) || h > 23 || m > 59 || sec > 59 || year < 1970 {
        return None;
    }
    let secs = days_from_civil(year, month, day) * 86_400 + h * 3600 + m * 60 + sec;
    secs.checked_mul(1000)
}

/// Epoch milliseconds as `YYYY-MM-DDTHH:MM:SSZ`; absent, null or `<= 0` is `-`.
pub(crate) fn format_utc(ms: Option<i64>) -> String {
    let Some(ms) = ms.filter(|m| *m > 0) else {
        return EMPTY.to_string();
    };
    utc(ms)
}

/// Time since `at` as `Ns`, `Nm`, `Nh` or `Nd` by the local clock; a future time is `0s`.
fn format_ago(now_ms: i64, at: Option<i64>) -> String {
    let Some(at) = at.filter(|a| *a > 0) else {
        return EMPTY.to_string();
    };
    let secs = now_ms.saturating_sub(at).max(0) / 1000;
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// `HH:MM:SSZ` of a UTC instant, for the watch header.
fn format_clock(ms: i64) -> String {
    let of_day = (ms / 1000).rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// The instant the summary line shows, and whose clock it is.
struct Clock {
    /// `server now` or `local now`.
    label: &'static str,
    ms: i64,
}

fn render_table(rows: &[DeviceRow], details: bool, now_ms: i64) -> String {
    if details {
        return render_details(
            rows,
            &Clock {
                label: "local now",
                ms: now_ms,
            },
        );
    }
    let mut out = format!("devices: {}\n", rows.len());
    if rows.is_empty() {
        return out;
    }
    let header = vec!["ID", "UPDATE", "LAST POLL", "AGO"];
    let mut table: Vec<Vec<String>> = vec![header.into_iter().map(str::to_string).collect()];
    for r in rows {
        table.push(vec![
            opt_cell(Some(&r.id), ID_MAX),
            opt_cell(r.update.as_deref(), UPDATE_MAX),
            format_utc(r.last_poll_ms),
            format_ago(now_ms, r.last_poll_ms),
        ]);
    }
    out.push_str(&grid(&table));
    out
}

/// `server now: T   poll interval: N s   devices: N`; the interval is the first one any
/// device has (a mixed fleet shows the first device's value), and the part is left out when
/// none has. Whole seconds, truncated.
fn summary(rows: &[DeviceRow], clock: &Clock) -> String {
    let mut out = format!("{}: {}", clock.label, format_utc(Some(clock.ms)));
    if let Some(ms) = rows.iter().find_map(|r| r.poll_ms) {
        out.push_str(&format!("   poll interval: {} s", ms / 1000));
    }
    out.push_str(&format!("   devices: {}\n", rows.len()));
    out
}

/// The cells of one `--details` row, capped, in `DETAIL_HEADER` order.
fn detail_cells(r: &DeviceRow) -> [String; 10] {
    let d = r.details.clone().unwrap_or_default();
    let installed = match (&d.installed, &r.last_known) {
        (Some(v), _) => v.clone(),
        (None, Some(k)) => format!("{k} (last known)"),
        (None, None) => "unknown".to_string(),
    };
    // Compared as raw versions, not as the text with its suffix.
    let known = d.installed.as_ref().or(r.last_known.as_ref());
    let mismatch = match (&d.reported, known) {
        (Some(rep), Some(k)) if rep != k => "yes",
        _ => "no",
    };
    [
        opt_cell(Some(&r.id), DETAIL_MAX[0]),
        opt_cell(d.chip.as_deref(), DETAIL_MAX[1]),
        opt_cell(Some(&installed), DETAIL_MAX[2]),
        opt_cell(d.reported.as_deref(), DETAIL_MAX[3]),
        mismatch.to_string(),
        opt_cell(r.health.as_deref(), DETAIL_MAX[5]),
        opt_cell(r.health_reason.as_deref(), DETAIL_MAX[6]),
        cell(&format_utc(r.last_poll_ms), DETAIL_MAX[7]),
        cell(&format_utc(r.last_feedback_ms), DETAIL_MAX[8]),
        opt_cell(d.last_action.as_deref(), DETAIL_MAX[9]),
    ]
}

/// The layout of the fleet backend's device listing: the summary line, then ten columns. Nothing but the
/// summary for zero devices.
fn render_details(rows: &[DeviceRow], clock: &Clock) -> String {
    let mut out = summary(rows, clock);
    if rows.is_empty() {
        return out;
    }
    let mut table: Vec<Vec<String>> =
        vec![DETAIL_HEADER.iter().map(|h| (*h).to_string()).collect()];
    table.extend(rows.iter().map(|r| detail_cells(r).to_vec()));
    out.push_str(&grid(&table));
    out
}

// ---- watch ----------------------------------------------------------------------------------

#[derive(Debug)]
enum WatchEnd {
    /// The first failed refresh ends the run; it is never retried.
    Fleet(FleetError),
    Output(io::Error),
}

fn write_frame(
    out: &mut dyn Write,
    secs: u16,
    at_ms: i64,
    table: &str,
    is_terminal: bool,
    first: bool,
) -> io::Result<()> {
    if is_terminal {
        out.write_all(CLEAR_SCREEN)?;
    } else if !first {
        writeln!(out)?;
    }
    writeln!(out, "{}, every {secs}s, Ctrl-C stops", format_clock(at_ms))?;
    writeln!(out)?;
    out.write_all(table.as_bytes())?;
    out.flush()
}

/// Refresh, draw, sleep, until a refresh fails (or stdout is closed, which ends it quietly).
/// `refresh` returns the instant it read the clock at and the rendered table.
fn watch(
    secs: u16,
    mut refresh: impl FnMut() -> Result<(i64, String), FleetError>,
    mut sleep: impl FnMut(Duration),
    is_terminal: bool,
    out: &mut dyn Write,
) -> Result<(), WatchEnd> {
    let mut first = true;
    loop {
        let (at_ms, table) = refresh().map_err(WatchEnd::Fleet)?;
        match write_frame(out, secs, at_ms, &table, is_terminal, first) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            Err(e) => return Err(WatchEnd::Output(e)),
        }
        first = false;
        sleep(Duration::from_secs(u64::from(secs)));
    }
}

// ---- --json ---------------------------------------------------------------------------------

/// Checks the device view strictly: the summary, and per device its id, a `health` from the
/// closed set, the reason, the mismatch flag and the optional times. Unknown fields pass.
fn validate_device_view(view: &Value) -> Result<(), String> {
    let top = Fields::of(view, "the view")?;
    top.u64("now")?;
    top.u64("intervalMs")?;
    for (i, device) in top.array("devices")?.iter().enumerate() {
        let d = Fields::of(device, format!("device {}", i + 1))?;
        d.str("controllerId")?;
        d.one_of("health", &HEALTHS)?;
        d.str("healthReason")?;
        d.bool("versionMismatch")?;
        d.opt_str("chip")?;
        d.opt_str("reportedVersion")?;
        d.opt_u64("lastPollAt")?;
        d.opt_u64("lastFeedbackAt")?;
    }
    Ok(())
}

/// The backend's JSON for the terminal: validated first (an unknown `health` is an error that
/// does not echo the value), then re-serialised with sorted keys, every field kept, and
/// terminal-unsafe characters as `\uXXXX` escapes.
fn render_device_json(body: &str) -> Result<String, String> {
    let value = parse_json(body)?;
    validate_device_view(&value)?;
    let pretty = serde_json::to_string_pretty(&value)
        .map_err(|_| "the view cannot be written as JSON".to_string())?;
    let mut out = terminal_safe_json(&pretty);
    out.push('\n');
    Ok(out)
}

fn device_json(client: &Client) -> Result<String, FleetError> {
    let body = client.send(&Request::get(FLEET_DEVICES_PATH))?;
    render_device_json(&body).map_err(|why| {
        FleetError::Request(format!(
            "{} did not send a fleet device view ({why})",
            client.base_url()
        ))
    })
}

// ---- command --------------------------------------------------------------------------------

/// One fetch: the clock reading and the rendered table.
fn snapshot(client: &Client, details: bool) -> Result<(i64, String), FleetError> {
    let (mut rows, date) = fetch_rows(client)?;
    if details {
        for row in &mut rows {
            row.details = fetch_details(client, &row.id)?;
        }
    }
    let now = now_ms();
    if !details {
        return Ok((now, render_table(&rows, false, now)));
    }
    // The server's clock when it sent a readable Date header, else this machine's.
    let clock = match date.as_deref().and_then(parse_http_date) {
        Some(ms) => Clock {
            label: "server now",
            ms,
        },
        None => Clock {
            label: "local now",
            ms: now,
        },
    };
    Ok((now, render_details(&rows, &clock)))
}

/// The table on stdout, once or every `--watch` seconds; failures on stderr with the same
/// exit codes as `fleet next-version`.
pub fn devices(args: DevicesArgs) -> anyhow::Result<ExitCode> {
    use anyhow::Context as _;
    let access = Access::resolve(args.mgmt_url.as_deref())?;
    let mut client = access.connect()?;
    let details = args.details;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if args.json {
        let json = device_json(&client)?;
        out.write_all(json.as_bytes())
            .and_then(|()| out.flush())
            .context(crate::fleet::StdoutWrite(
                "failed to write the device view to stdout",
            ))?;
        return Ok(ExitCode::SUCCESS);
    }
    let Some(secs) = args.watch else {
        let (_, table) = snapshot(&client, details)?;
        return match out.write_all(table.as_bytes()).and_then(|()| out.flush()) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
            Err(e) => Err(e).context(crate::fleet::StdoutWrite(
                "failed to write the device table to stdout",
            )),
        };
    };
    let is_terminal = out.is_terminal();
    let mut first = true;
    let result = watch(
        secs,
        || {
            // A pooled connection can die while the command sleeps.
            if !first {
                client.reconnect();
            }
            first = false;
            snapshot(&client, details)
        },
        std::thread::sleep,
        is_terminal,
        &mut out,
    );
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(WatchEnd::Fleet(e)) => Err(e.into()),
        Err(WatchEnd::Output(e)) => Err(e).context(crate::fleet::StdoutWrite(
            "failed to write the device table to stdout",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, last_poll_ms: Option<i64>) -> DeviceRow {
        DeviceRow {
            id: id.to_string(),
            update: Some("in_sync".into()),
            last_poll_ms,
            ..blank()
        }
    }

    fn blank() -> DeviceRow {
        DeviceRow {
            id: String::new(),
            update: None,
            last_poll_ms: None,
            health: None,
            health_reason: None,
            last_feedback_ms: None,
            last_known: None,
            poll_ms: None,
            details: None,
        }
    }

    #[test]
    fn targets_page_reads_the_standard_fields() {
        let body = r#"{"size":3,"total":3,"content":[
            {"controllerId":"a1","updateStatus":"in_sync","lastControllerRequestAt":1700000000000},
            {"controllerId":"b2","updateStatus":null,"lastControllerRequestAt":null},
            {"controllerId":"c3"}]}"#;
        let page = parse_targets_page(body).expect("page");
        assert_eq!((page.count, page.total), (3, Some(3)));
        assert_eq!(
            page.items,
            vec![
                DeviceRow {
                    id: "a1".into(),
                    update: Some("in_sync".into()),
                    last_poll_ms: Some(1_700_000_000_000),
                    ..blank()
                },
                row_with("b2", None, None),
                row_with("c3", None, None),
            ]
        );
        assert!(page.first.is_some());
    }

    fn row_with(id: &str, update: Option<&str>, poll: Option<i64>) -> DeviceRow {
        DeviceRow {
            id: id.into(),
            update: update.map(str::to_string),
            last_poll_ms: poll,
            ..blank()
        }
    }

    #[test]
    fn targets_page_rejects_malformed_answers() {
        assert!(parse_targets_page("nope").is_err());
        assert!(parse_targets_page(r#"{"total":1}"#).is_err());
        let e = parse_targets_page(r#"{"content":[{"updateStatus":"x"}]}"#).expect_err("no id");
        assert!(e.contains("controllerId"), "{e}");
        // Wrongly typed numbers are tolerated, never unwrapped.
        let page = parse_targets_page(
            r#"{"total":"many","content":[{"controllerId":"a","lastControllerRequestAt":"soon"}]}"#,
        )
        .expect("page");
        assert_eq!(page.total, None);
        assert_eq!(page.items[0].last_poll_ms, None);
    }

    #[test]
    fn duplicates_collapse_in_server_order() {
        let rows = vec![row("b", None), row("a", None), row("b", Some(5))];
        let ids: Vec<String> = dedup_by_id(rows).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["b", "a"]);
    }

    #[test]
    fn actions_read_status_and_code() {
        let v: Value =
            serde_json::from_str(r#"{"status":"finished","lastStatusCode":200}"#).expect("json");
        assert_eq!(action_text(&v).as_deref(), Some("finished 200"));
        let v: Value = serde_json::from_str(r#"{"id":3,"status":"finished","lastStatusCode":200}"#)
            .expect("json");
        assert_eq!(action_text(&v).as_deref(), Some("3 finished 200"));
        let v: Value = serde_json::from_str(r#"{"id":4,"status":"running","lastStatusCode":null}"#)
            .expect("json");
        assert_eq!(action_text(&v).as_deref(), Some("4 running"));
        assert_eq!(action_text(&Value::Null), None);
    }

    #[test]
    fn utc_formats_known_instants() {
        assert_eq!(format_utc(Some(1_000)), "1970-01-01T00:00:01Z");
        // 2024-02-29 is a leap day.
        assert_eq!(format_utc(Some(1_709_208_000_000)), "2024-02-29T12:00:00Z");
        assert_eq!(format_utc(Some(1_795_914_061_999)), "2026-11-29T01:01:01Z");
        assert!(format_utc(Some(i64::MAX)).ends_with("Z"));
    }

    #[test]
    fn missing_null_and_non_positive_times_are_a_dash() {
        for t in [None, Some(0), Some(-5), Some(i64::MIN)] {
            assert_eq!(format_utc(t), "-");
            assert_eq!(format_ago(1_000_000, t), "-");
        }
    }

    #[test]
    fn ago_boundaries() {
        let at = 1_000_000_000_000i64;
        let ago = |secs: i64| format_ago(at + secs * 1000, Some(at));
        assert_eq!(ago(0), "0s");
        assert_eq!(ago(59), "59s");
        assert_eq!(ago(60), "1m");
        assert_eq!(ago(3599), "59m");
        assert_eq!(ago(3600), "1h");
        assert_eq!(ago(86_399), "23h");
        assert_eq!(ago(86_400), "1d");
        // A time ahead of the local clock is 0s, not a wrapped number.
        assert_eq!(ago(-30), "0s");
        assert_eq!(format_ago(i64::MIN, Some(i64::MAX)), "0s");
    }

    #[test]
    fn clock_header_is_utc_time_of_day() {
        assert_eq!(format_clock(1_795_914_061_999), "01:01:01Z");
        assert_eq!(format_clock(0), "00:00:00Z");
    }

    #[test]
    fn lean_table_aligns_columns_without_trailing_blanks() {
        let now = 1_700_000_090_000;
        let rows = vec![
            row("clock-1", Some(1_700_000_000_000)),
            row("a-much-longer-id", None),
        ];
        let expected = format!(
            "devices: 2\n{:<16}  {:<7}  {:<20}  AGO\n{:<16}  {:<7}  {:<20}  1m\n{:<16}  {:<7}  {:<20}  -\n",
            "ID",
            "UPDATE",
            "LAST POLL",
            "clock-1",
            "in_sync",
            "2023-11-14T22:13:20Z",
            "a-much-longer-id",
            "in_sync",
            "-",
        );
        assert_eq!(render_table(&rows, false, now), expected);
    }

    #[test]
    fn zero_devices_print_only_the_count() {
        assert_eq!(render_table(&[], false, 0), "devices: 0\n");
        assert_eq!(
            render_table(&[], true, 1_795_342_530_000),
            "local now: 2026-11-22T10:15:30Z   devices: 0\n"
        );
    }

    #[test]
    fn hostile_text_is_escaped_in_cells() {
        assert_eq!(cell("a\u{1b}[31mb", 40), "a\\u{1b}[31mb");
        assert_eq!(cell("x\ny", 40), "x\\u{a}y");
        assert_eq!(cell("ab\u{202e}cd", 40), "ab\\u{202e}cd");
        assert_eq!(cell("a\u{200b}b\u{feff}", 40), "a\\u{200b}b\\u{feff}");
        assert_eq!(cell("\u{7}", 40), "\\u{7}");
        // Invisible format characters, so two ids cannot differ unseen.
        assert_eq!(cell("a\u{ad}b\u{2060}", 40), "a\\u{ad}b\\u{2060}");
        assert_eq!(cell("a\u{fe0f}\u{e0041}", 40), "a\\u{fe0f}\\u{e0041}");
        // No quotes are added.
        assert_eq!(cell("plain", 40), "plain");
    }

    #[test]
    fn an_empty_or_dot_id_is_not_addressable() {
        for id in ["", ".", ".."] {
            assert!(is_unaddressable(id), "{id:?}");
        }
        for id in ["a", "...", "a..", ".a", "dev-one"] {
            assert!(!is_unaddressable(id), "{id:?}");
        }
        let table = render_table(&[row("", None)], false, 0);
        assert!(
            table.lines().nth(2).is_some_and(|l| l.starts_with("-  ")),
            "{table:?}"
        );
    }

    #[test]
    fn long_text_is_cut_with_an_ellipsis() {
        assert_eq!(cell("abcdef", 6), "abcdef");
        assert_eq!(cell("abcdefg", 6), "abcde…");
        assert_eq!(cell(&"x".repeat(500), 10).chars().count(), 10);
        // An escape is never cut in the middle.
        assert_eq!(cell("ab\u{1b}cd", 5), "ab…");
        assert_eq!(cell("abc", 0), "");
    }

    #[test]
    fn a_hostile_id_cannot_reach_the_table_raw() {
        let rows = vec![row("evil\u{1b}[2J\nrow\u{202e}", None)];
        let table = render_table(&rows, false, 0);
        assert!(
            !table.contains('\u{1b}') && !table.contains('\u{202e}'),
            "{table:?}"
        );
        assert_eq!(table.lines().count(), 3, "{table:?}");
    }

    #[test]
    fn details_columns_show_dashes_for_what_is_missing() {
        let mut full = row("a", Some(1_700_000_000_000));
        full.details = Some(Details {
            chip: Some("esp32c3".into()),
            installed: Some("0.2.0".into()),
            reported: Some("0.2.0".into()),
            last_action: Some("7 finished 200".into()),
        });
        let gone = row("b", None);
        let table = render_table(&[full, gone], true, 1_700_000_090_000);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines[0], "local now: 2023-11-14T22:14:50Z   devices: 2");
        assert_eq!(
            tokens(lines[1]),
            [
                "ID",
                "CHIP",
                "INSTALLED",
                "REPORTED",
                "MISMATCH",
                "HEALTH",
                "REASON",
                "LAST",
                "POLL",
                "LAST",
                "FEEDBACK",
                "LAST",
                "ACTION"
            ]
        );
        assert_eq!(
            tokens(lines[2]),
            [
                "a",
                "esp32c3",
                "0.2.0",
                "0.2.0",
                "no",
                "-",
                "-",
                "2023-11-14T22:13:20Z",
                "-",
                "7",
                "finished",
                "200"
            ]
        );
        assert_eq!(
            tokens(lines[3]),
            ["b", "-", "unknown", "-", "no", "-", "-", "-", "-", "-"]
        );
    }

    fn tokens(line: &str) -> Vec<&str> {
        line.split_whitespace().collect()
    }

    fn golden_rows() -> Vec<DeviceRow> {
        let a = DeviceRow {
            id: "dev-a1".into(),
            health: Some("ok".into()),
            health_reason: Some("action 3 finished".into()),
            last_poll_ms: Some(1_795_342_500_000),
            last_feedback_ms: Some(1_795_342_400_000),
            poll_ms: Some(30_000),
            details: Some(Details {
                chip: Some("esp32c6".into()),
                installed: Some("1.2.0".into()),
                reported: Some("1.2.0".into()),
                last_action: Some("3 finished".into()),
            }),
            ..blank()
        };
        let b = DeviceRow {
            id: "dev-b2".into(),
            health: Some("rolled_back".into()),
            health_reason: Some("action 4 rolled back (1004)".into()),
            last_poll_ms: Some(1_795_342_520_000),
            last_known: Some("1.0.0".into()),
            details: Some(Details {
                reported: Some("0.9.0".into()),
                last_action: Some("4 error 1004".into()),
                ..Details::default()
            }),
            ..blank()
        };
        let c = DeviceRow {
            id: "dev-c3".into(),
            health: Some("never_polled".into()),
            health_reason: Some("no poll yet".into()),
            details: Some(Details::default()),
            ..blank()
        };
        vec![a, b, c]
    }

    const NOW: Clock = Clock {
        label: "server now",
        ms: 1_795_342_530_000,
    };

    #[test]
    fn golden_table_renders_byte_for_byte() {
        let expected = "\
server now: 2026-11-22T10:15:30Z   poll interval: 30 s   devices: 3
ID      CHIP     INSTALLED           REPORTED  MISMATCH  HEALTH        REASON                       LAST POLL             LAST FEEDBACK         LAST ACTION
dev-a1  esp32c6  1.2.0               1.2.0     no        ok            action 3 finished            2026-11-22T10:15:00Z  2026-11-22T10:13:20Z  3 finished
dev-b2  -        1.0.0 (last known)  0.9.0     yes       rolled_back   action 4 rolled back (1004)  2026-11-22T10:15:20Z  -                     4 error 1004
dev-c3  -        unknown             -         no        never_polled  no poll yet                  -                     -                     -
";
        assert_eq!(render_details(&golden_rows(), &NOW), expected);
    }

    #[test]
    fn empty_fleet_prints_only_the_summary_line() {
        assert_eq!(
            render_details(&[], &NOW),
            "server now: 2026-11-22T10:15:30Z   devices: 0\n"
        );
    }

    #[test]
    fn summary_without_pollstatus_omits_interval() {
        let mut rows = golden_rows();
        rows[0].poll_ms = None;
        let s = summary(&rows, &NOW);
        assert_eq!(s, "server now: 2026-11-22T10:15:30Z   devices: 3\n");
    }

    #[test]
    fn poll_interval_needs_a_positive_gap() {
        let ps = |last: i64, next: i64| serde_json::json!({"lastRequestAt": last, "nextExpectedRequestAt": next});
        assert_eq!(poll_interval_ms(&ps(1_000, 31_000)), Some(30_000));
        assert_eq!(poll_interval_ms(&ps(31_000, 1_000)), None);
        assert_eq!(poll_interval_ms(&ps(1_000, 1_000)), None);
        assert_eq!(poll_interval_ms(&Value::Null), None);
    }

    #[test]
    fn summary_truncates_to_whole_seconds_and_first_device_wins() {
        let mut rows = golden_rows();
        rows[0].poll_ms = Some(29_999);
        rows[1].poll_ms = Some(5_000);
        assert!(summary(&rows, &NOW).contains("poll interval: 29 s"));
    }

    #[test]
    fn parse_http_date_reads_imf_fixdate_and_rejects_others() {
        assert_eq!(
            parse_http_date("Sun, 22 Nov 2026 10:15:30 GMT"),
            Some(1_795_342_530_000)
        );
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(
            parse_http_date("Thu, 29 Feb 2024 12:00:00 GMT"),
            Some(1_709_208_000_000)
        );
        for bad in [
            "Sunday, 22-Nov-26 10:15:30 GMT",
            "Sun Nov 22 10:15:30 2026",
            "Sun, 22 Nox 2026 10:15:30 GMT",
            "Sun, 22 Nov 2026 10:15:30",
            "Sun, 22 Nov 2026 10:15:30 UTC",
            "Sun, 22 Nov 2026 24:15:30 GMT",
            "Sun, 22 Nov 2026 10:60:30 GMT",
            "Sun, 32 Nov 2026 10:15:30 GMT",
            "Sun, 31 Feb 2026 10:15:30 GMT",
            "Fri, 31 Apr 2026 10:00:00 GMT",
            "Thu, 29 Feb 2026 12:00:00 GMT",
            "Sun, 22 Nov 2026 10:15 GMT",
            "",
        ] {
            assert_eq!(parse_http_date(bad), None, "{bad:?}");
        }
    }

    fn with_details(
        installed: Option<&str>,
        reported: Option<&str>,
        known: Option<&str>,
    ) -> DeviceRow {
        DeviceRow {
            id: "d".into(),
            last_known: known.map(str::to_string),
            details: Some(Details {
                installed: installed.map(str::to_string),
                reported: reported.map(str::to_string),
                ..Details::default()
            }),
            ..blank()
        }
    }

    #[test]
    fn installed_rule_cases() {
        let installed = |r: &DeviceRow| detail_cells(r)[2].clone();
        assert_eq!(installed(&with_details(Some("1.0.0"), None, None)), "1.0.0");
        assert_eq!(
            installed(&with_details(None, None, Some("0.9.0"))),
            "0.9.0 (last known)"
        );
        assert_eq!(installed(&with_details(None, None, None)), "unknown");
        assert_eq!(
            installed(&with_details(Some("1.0.0"), None, Some("0.9.0"))),
            "1.0.0"
        );
    }

    #[test]
    fn mismatch_rule_cases() {
        let mismatch = |r: &DeviceRow| detail_cells(r)[4].clone();
        assert_eq!(
            mismatch(&with_details(Some("1.0.0"), Some("1.0.0"), None)),
            "no"
        );
        assert_eq!(
            mismatch(&with_details(Some("1.0.0"), Some("0.9.0"), None)),
            "yes"
        );
        // Against the last known version when nothing is installed.
        assert_eq!(
            mismatch(&with_details(None, Some("0.9.0"), Some("1.0.0"))),
            "yes"
        );
        assert_eq!(
            mismatch(&with_details(None, Some("1.0.0"), Some("1.0.0"))),
            "no"
        );
        // The installed version wins over the last known one.
        assert_eq!(
            mismatch(&with_details(Some("1.0.0"), Some("1.0.0"), Some("0.5.0"))),
            "no"
        );
        assert_eq!(mismatch(&with_details(Some("1.0.0"), None, None)), "no");
        assert_eq!(mismatch(&with_details(None, Some("1.0.0"), None)), "no");
        // The device vanished: no details, but the last known version still shows.
        let gone = DeviceRow {
            last_known: Some("1.0.0".into()),
            ..blank()
        };
        let cells = detail_cells(&gone);
        assert_eq!(
            (
                &cells[1][..],
                &cells[2][..],
                &cells[3][..],
                &cells[4][..],
                &cells[9][..]
            ),
            ("-", "1.0.0 (last known)", "-", "no", "-")
        );
    }

    #[test]
    fn last_action_with_and_without_code() {
        let ok: Value = serde_json::from_str(r#"{"id":3,"status":"finished"}"#).expect("json");
        let err: Value = serde_json::from_str(r#"{"id":4,"status":"error","lastStatusCode":1004}"#)
            .expect("json");
        assert_eq!(action_text(&ok).as_deref(), Some("3 finished"));
        assert_eq!(action_text(&err).as_deref(), Some("4 error 1004"));
    }

    fn action_of(json: &str) -> Option<String> {
        action_text(&serde_json::from_str::<Value>(json).expect("json"))
    }

    #[test]
    fn closing_code_rule_per_case() {
        // Present integer: shown, over a different lastStatusCode.
        assert_eq!(
            action_of(r#"{"id":4,"status":"error","lastStatusCode":50,"fleetClosingCode":1004}"#)
                .as_deref(),
            Some("4 error 1004")
        );
        // Present integer without lastStatusCode.
        assert_eq!(
            action_of(r#"{"id":4,"status":"error","fleetClosingCode":1004}"#).as_deref(),
            Some("4 error 1004")
        );
        // Present null: none, even with a lastStatusCode.
        assert_eq!(
            action_of(r#"{"id":4,"status":"error","lastStatusCode":50,"fleetClosingCode":null}"#)
                .as_deref(),
            Some("4 error")
        );
        // Present, any other type: none.
        for bad in [r#""1004""#, "10.5", "{}", "[1]", "true"] {
            let json = format!(
                r#"{{"id":4,"status":"error","lastStatusCode":50,"fleetClosingCode":{bad}}}"#
            );
            assert_eq!(action_of(&json).as_deref(), Some("4 error"), "{bad}");
        }
        // Absent: lastStatusCode, as before; a non-error action keeps it.
        assert_eq!(
            action_of(r#"{"id":3,"status":"finished","lastStatusCode":200}"#).as_deref(),
            Some("3 finished 200")
        );
        // Key on an action without an id.
        assert_eq!(
            action_of(r#"{"status":"error","lastStatusCode":50,"fleetClosingCode":7}"#).as_deref(),
            Some("error 7")
        );
        assert_eq!(
            action_of(r#"{"status":"error","lastStatusCode":50,"fleetClosingCode":null}"#)
                .as_deref(),
            Some("error")
        );
        // Negative and very large integers; one beyond i64 is not an integer here.
        assert_eq!(
            action_of(r#"{"id":1,"status":"error","fleetClosingCode":-3}"#).as_deref(),
            Some("1 error -3")
        );
        assert_eq!(
            action_of(r#"{"id":1,"status":"error","fleetClosingCode":9223372036854775807}"#)
                .as_deref(),
            Some("1 error 9223372036854775807")
        );
        assert_eq!(
            action_of(r#"{"id":1,"status":"error","lastStatusCode":5,"fleetClosingCode":18446744073709551615}"#)
                .as_deref(),
            Some("1 error")
        );
    }

    #[test]
    fn unknown_and_hostile_health_is_escaped_and_capped() {
        let mut r = with_details(None, None, None);
        r.health = Some("brand_new".into());
        assert_eq!(detail_cells(&r)[5], "brand_new");
        r.health = Some("x\u{1b}[2J".into());
        r.health_reason = Some("y".repeat(200));
        let cells = detail_cells(&r);
        assert_eq!(cells[5], "x\\u{1b}[2J");
        assert_eq!(cells[6].chars().count(), 72);
        assert!(cells[6].ends_with('…'));
        assert!(!render_details(&[r], &NOW).contains('\u{1b}'));
    }

    #[test]
    fn feedback_non_positive_is_a_dash() {
        for t in [None, Some(0), Some(-1)] {
            let mut r = blank();
            r.last_feedback_ms = t;
            assert_eq!(detail_cells(&r)[8], "-");
        }
    }

    #[test]
    fn targets_page_reads_fleet_fields_and_pollstatus() {
        let body = r#"{"total":3,"content":[
            {"controllerId":"a","fleetHealth":"ok","fleetHealthReason":"r","fleetLastFeedbackAt":5,
             "fleetLastKnownInstalledVersion":"1.0.0",
             "pollStatus":{"lastRequestAt":1000,"nextExpectedRequestAt":31000}},
            {"controllerId":"b","fleetHealth":7,"fleetLastFeedbackAt":"x",
             "pollStatus":{"lastRequestAt":5000,"nextExpectedRequestAt":5000}},
            {"controllerId":"c","pollStatus":{"lastRequestAt":1}}]}"#;
        let items = parse_targets_page(body).expect("page").items;
        assert_eq!(items[0].health.as_deref(), Some("ok"));
        assert_eq!(items[0].health_reason.as_deref(), Some("r"));
        assert_eq!(items[0].last_feedback_ms, Some(5));
        assert_eq!(items[0].last_known.as_deref(), Some("1.0.0"));
        assert_eq!(items[0].poll_ms, Some(30_000));
        assert_eq!(
            (items[1].health.clone(), items[1].last_feedback_ms),
            (None, None)
        );
        assert_eq!(items[1].poll_ms, None);
        assert_eq!(items[2].poll_ms, None);
    }

    struct Failing(io::ErrorKind);
    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.0))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(self.0))
        }
    }

    /// Scripted refreshes: `ok` frames, then a failure.
    fn scripted(ok: usize) -> impl FnMut() -> Result<(i64, String), FleetError> {
        let mut n = 0;
        move || {
            n += 1;
            if n <= ok {
                Ok((1_795_914_061_000, format!("devices: {n}\n")))
            } else {
                Err(FleetError::Rejected {
                    url: "u".into(),
                    status: 401,
                })
            }
        }
    }

    #[test]
    fn watch_frames_without_a_terminal_have_no_escape_codes() {
        let mut out = Vec::new();
        let mut slept = Vec::new();
        let end = watch(10, scripted(2), |d| slept.push(d), false, &mut out);
        let Err(WatchEnd::Fleet(e)) = end else {
            panic!("expected the failed refresh to end the watch")
        };
        assert_eq!(e.exit_code(), 4);
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(
            text,
            "01:01:01Z, every 10s, Ctrl-C stops\n\ndevices: 1\n\
             \n01:01:01Z, every 10s, Ctrl-C stops\n\ndevices: 2\n"
        );
        assert!(!text.contains('\u{1b}'));
        assert_eq!(slept, vec![Duration::from_secs(10); 2]);
    }

    #[test]
    fn watch_clears_the_screen_on_a_terminal() {
        let mut out = Vec::new();
        let _ = watch(30, scripted(2), |_| {}, true, &mut out);
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(text.matches("\u{1b}[H\u{1b}[2J").count(), 2);
        assert!(text.starts_with("\u{1b}[H\u{1b}[2J01:01:01Z, every 30s, Ctrl-C stops\n\n"));
    }

    #[test]
    fn watch_stops_before_sleeping_when_the_first_refresh_fails() {
        let mut slept = 0;
        let mut out = Vec::new();
        let end = watch(10, scripted(0), |_| slept += 1, false, &mut out);
        assert!(matches!(end, Err(WatchEnd::Fleet(_))));
        assert_eq!((slept, out.len()), (0, 0));
    }

    #[test]
    fn a_closed_stdout_ends_the_watch_quietly() {
        let mut slept = 0;
        let end = watch(
            10,
            scripted(5),
            |_| slept += 1,
            false,
            &mut Failing(io::ErrorKind::BrokenPipe),
        );
        assert!(end.is_ok());
        assert_eq!(slept, 0);
    }

    #[test]
    fn any_other_write_error_is_an_error() {
        let end = watch(
            10,
            scripted(5),
            |_| {},
            false,
            &mut Failing(io::ErrorKind::PermissionDenied),
        );
        assert!(matches!(end, Err(WatchEnd::Output(_))));
    }
}
