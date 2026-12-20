//! `fleet bundles`: the release bundles the fleet backend stores, as a table or merged JSON,
//! and `delete` (here) and `push` (`push.rs`) to remove or upload one.
//!
//! This is the fleet backend's own route (`GET /rest/v1/fleet/bundles`, ADR-008), newest first,
//! 1000 rows a page. The listing is whole or it is an error: `nextAfter` is followed for at
//! most `MAX_PAGES` pages, and a longer listing is refused instead of shown cut. Every cell is
//! untrusted server text and goes through `text::cell`.

use std::io::Write as _;
use std::process::ExitCode;

use anyhow::Context as _;
use serde_json::Value;

use crate::fleet::text::{cell, grid, opt_cell, terminal_safe_json, utc};
use crate::fleet::view::{Fields, name_in, parse_json};
use crate::fleet::{Access, FleetError, Method, Request};

pub(crate) mod assign;
mod push;
pub(crate) mod resolve;
pub use assign::{AssignArgs, assign};
pub use push::{PushArgs, push};

const BUNDLES_PATH: &str = "/rest/v1/fleet/bundles";
/// The server's largest page.
const PAGE_ROWS: u32 = 1000;
/// A listing past this many pages is refused, not cut.
const MAX_PAGES: usize = 20;
/// 1000 rows of a few hundred bytes each; far below this, and a sane ceiling for a hostile one.
const BODY_MAX: u64 = 8 * 1024 * 1024;
/// The delete lookup reads at most this many listing pages (newest first) to find the id.
const DELETE_MAX_PAGES: usize = 20;
/// Longest server string shown in a one-line answer, in characters.
const SHOWN_MAX: usize = 100;
/// What to do when the answer to the delete never came.
const DELETE_LOST_HINT: &str =
    "the bundle may be deleted: list the bundles (`fleet bundles --deleted`) before retrying";
/// Hex digits of the sha256 shown.
const SHORT_SHA: usize = 12;

/// Why a bundle cannot be deleted: the closed set of `blockedBy` wire names.
const BLOCKED_BY: [&str; 5] = [
    "assigned",
    "installed",
    "open_action",
    "last_installed",
    "rollout",
];

/// Header and widest cell of each column, in characters after escaping.
const COLUMNS: [(&str, usize); 11] = [
    ("ID", 20),
    ("NAME", 64),
    ("VERSION", 32),
    ("CHIP", 16),
    ("SIZE", 12),
    ("SHA256", SHORT_SHA),
    ("CREATED", 20),
    ("TARGET", 20),
    ("STATE", 7),
    ("REFS", 24),
    ("DELETABLE", 48),
];

pub struct ListArgs {
    pub json: bool,
    pub deleted: bool,
    pub mgmt_url: Option<String>,
}

// ---- the view -------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BundleRow {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) chip: Option<String>,
    size_bytes: Option<u64>,
    sha256: Option<String>,
    created_at: u64,
    pub(crate) bound_target: Option<String>,
    deleted_at: Option<u64>,
    assigned_to: u64,
    installed_on: u64,
    open_actions: u64,
    rollouts: u64,
    deletable: bool,
    blocked_by: Vec<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
struct BundleView {
    now: u64,
    used_bytes: u64,
    max_bytes: u64,
    count: u64,
    max_count: u64,
    total: u64,
    next_after: Option<u64>,
    bundles: Vec<BundleRow>,
}

fn parse_row(value: &Value, n: usize) -> Result<BundleRow, String> {
    let f = Fields::of(value, format!("bundle {n}"))?;
    // Checked although the table does not show them: a row without them is not a bundle row.
    f.u64("artifacts")?;
    f.bool("downgrade")?;
    let mut blocked_by = Vec::new();
    for (i, reason) in f.array("blockedBy")?.iter().enumerate() {
        let at = format!("bundle {n}, blockedBy entry {}", i + 1);
        blocked_by.push(name_in(reason, &at, &BLOCKED_BY)?);
    }
    Ok(BundleRow {
        id: f.u64("id")?,
        name: f.str("name")?.to_string(),
        version: f.str("version")?.to_string(),
        chip: f.opt_str("chip")?.map(str::to_string),
        size_bytes: f.opt_u64("sizeBytes")?,
        sha256: f.opt_str("sha256")?.map(str::to_string),
        created_at: f.u64("createdAt")?,
        bound_target: f.opt_str("boundTarget")?.map(str::to_string),
        deleted_at: f.opt_u64("deletedAt")?,
        assigned_to: f.u64("assignedTo")?,
        installed_on: f.u64("installedOn")?,
        open_actions: f.u64("openActions")?,
        rollouts: f.u64("rollouts")?,
        deletable: f.bool("deletable")?,
        blocked_by,
    })
}

fn parse_view(value: &Value) -> Result<BundleView, String> {
    let f = Fields::of(value, "the view")?;
    let bundles = f
        .array("bundles")?
        .iter()
        .enumerate()
        .map(|(i, row)| parse_row(row, i + 1))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(BundleView {
        now: f.u64("now")?,
        used_bytes: f.u64("usedBytes")?,
        max_bytes: f.u64("maxBytes")?,
        count: f.u64("count")?,
        max_count: f.u64("maxCount")?,
        total: f.u64("total")?,
        next_after: f.opt_u64("nextAfter")?,
        bundles,
    })
}

// ---- paging ---------------------------------------------------------------------------------

/// Path and query of one listing page: the largest page, `deleted=true` when asked, `after` the
/// id the previous page ended on.
fn list_path(deleted: bool, after: Option<u64>) -> String {
    let mut query = vec![format!("limit={PAGE_ROWS}")];
    if deleted {
        query.push("deleted=true".to_string());
    }
    if let Some(id) = after {
        query.push(format!("after={id}"));
    }
    format!("{BUNDLES_PATH}?{}", query.join("&"))
}

fn not_a_view(url: &str, why: &str) -> FleetError {
    FleetError::Request(format!("{url} did not send a fleet bundle view ({why})"))
}

/// Every page as one: the first page's summary, the rows of every page in order, `nextAfter`
/// null. `page(after)` fetches one page's body.
struct Listing {
    view: BundleView,
    /// The first page's JSON with the merged rows and `nextAfter: null`: every field the
    /// server sent is still in it.
    document: Value,
}

fn whole_listing(
    url: &str,
    mut page: impl FnMut(Option<u64>) -> Result<String, FleetError>,
) -> Result<Listing, FleetError> {
    let not_a_view = |why: String| not_a_view(url, &why);
    let mut merged: Option<(BundleView, serde_json::Map<String, Value>)> = None;
    let mut after = None;
    for _ in 0..MAX_PAGES {
        let body = page(after)?;
        let value = parse_json(&body).map_err(not_a_view)?;
        let view = parse_view(&value).map_err(not_a_view)?;
        let Value::Object(mut object) = value else {
            return Err(not_a_view("the view is not a JSON object".into()));
        };
        let rows = object
            .remove("bundles")
            .and_then(|v| {
                if let Value::Array(a) = v {
                    Some(a)
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let next = view.next_after;
        match merged.as_mut() {
            None => {
                object.insert("bundles".to_string(), Value::Array(rows));
                merged = Some((view, object));
            }
            Some((first, document)) => {
                first.bundles.extend(view.bundles);
                if let Some(Value::Array(have)) = document.get_mut("bundles") {
                    have.extend(rows);
                }
            }
        }
        match next {
            None => {
                let Some((mut view, mut document)) = merged.take() else {
                    return Err(not_a_view("the first page is missing".into()));
                };
                view.next_after = None;
                document.insert("nextAfter".to_string(), Value::Null);
                return Ok(Listing {
                    view,
                    document: Value::Object(document),
                });
            }
            Some(n) if Some(n) == after => {
                return Err(FleetError::Request(format!(
                    "{url} repeats nextAfter {n}; the listing cannot be read completely"
                )));
            }
            Some(n) => after = Some(n),
        }
    }
    Err(FleetError::Request(format!(
        "the listing runs past {MAX_PAGES} pages of {PAGE_ROWS} rows and is not shown cut; delete bundles first"
    )))
}

// ---- rendering ------------------------------------------------------------------------------

fn ms(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn row_cells(b: &BundleRow) -> [String; 11] {
    let deleted = b.deleted_at.is_some();
    let deletable = if deleted {
        "-".to_string()
    } else if b.deletable {
        "yes".to_string()
    } else if b.blocked_by.is_empty() {
        "no".to_string()
    } else {
        b.blocked_by.join(",")
    };
    let short_sha: Option<String> = b
        .sha256
        .as_deref()
        .map(|h| h.chars().take(SHORT_SHA).collect());
    let state = if deleted { "deleted" } else { "live" };
    let refs = format!(
        "{}a {}i {}o {}r",
        b.assigned_to, b.installed_on, b.open_actions, b.rollouts
    );
    let size = b.size_bytes.map(|n| n.to_string());
    let widths = COLUMNS.map(|(_, w)| w);
    [
        cell(&b.id.to_string(), widths[0]),
        opt_cell(Some(&b.name), widths[1]),
        opt_cell(Some(&b.version), widths[2]),
        opt_cell(b.chip.as_deref(), widths[3]),
        opt_cell(size.as_deref(), widths[4]),
        opt_cell(short_sha.as_deref(), widths[5]),
        cell(&utc(ms(b.created_at)), widths[6]),
        opt_cell(b.bound_target.as_deref(), widths[7]),
        cell(state, widths[8]),
        cell(&refs, widths[9]),
        cell(&deletable, widths[10]),
    ]
}

fn render_table(view: &BundleView) -> String {
    let mut out = format!(
        "server now: {}   used: {}/{} bytes   count: {}/{}   total: {}\n",
        utc(ms(view.now)),
        view.used_bytes,
        view.max_bytes,
        view.count,
        view.max_count,
        view.total
    );
    if view.bundles.is_empty() {
        return out;
    }
    let mut table: Vec<Vec<String>> = vec![COLUMNS.iter().map(|(h, _)| (*h).to_string()).collect()];
    table.extend(view.bundles.iter().map(|b| row_cells(b).to_vec()));
    out.push_str(&grid(&table));
    out
}

fn render_json(document: &Value) -> Result<String, FleetError> {
    let pretty = serde_json::to_string_pretty(document).map_err(|_| {
        FleetError::Request("the bundle listing cannot be written as JSON".to_string())
    })?;
    let mut out = terminal_safe_json(&pretty);
    out.push('\n');
    Ok(out)
}

// ---- command --------------------------------------------------------------------------------

/// The listing on stdout; failures on stderr with the exit codes of `FleetError`.
pub fn list(args: ListArgs) -> anyhow::Result<ExitCode> {
    let access = Access::resolve(args.mgmt_url.as_deref())?;
    let client = access.connect()?;
    let listing = whole_listing(client.base_url(), |after| {
        let path = list_path(args.deleted, after);
        client.send(&Request::get(&path).max_body(BODY_MAX))
    })?;
    let text = if args.json {
        render_json(&listing.document)?
    } else {
        render_table(&listing.view)
    };
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .context(crate::fleet::StdoutWrite(
            "failed to write the bundle listing to stdout",
        ))?;
    Ok(ExitCode::SUCCESS)
}

// ---- delete ---------------------------------------------------------------------------------

pub struct DeleteArgs {
    pub id: u64,
    pub confirm: String,
    pub mgmt_url: Option<String>,
}

/// The row with `id` from the listing with deleted bundles, following `nextAfter` for at most
/// `DELETE_MAX_PAGES` pages. `page(after)` fetches and parses one.
fn find_bundle(
    id: u64,
    mut page: impl FnMut(Option<u64>) -> Result<BundleView, FleetError>,
) -> Result<BundleRow, FleetError> {
    let mut after = None;
    for _ in 0..DELETE_MAX_PAGES {
        let view = page(after)?;
        if let Some(row) = view.bundles.into_iter().find(|b| b.id == id) {
            return Ok(row);
        }
        match view.next_after {
            Some(next) if Some(next) != after => after = Some(next),
            Some(_) | None => {
                return Err(FleetError::Request(format!(
                    "no bundle with id {id} was found in the listing"
                )));
            }
        }
    }
    Err(FleetError::Request(format!(
        "no bundle with id {id} was found in the newest {DELETE_MAX_PAGES} pages of the listing"
    )))
}

/// Refuses unless `--confirm` repeats the row's `name@version` byte for byte and the bundle is
/// still live. The server's strings are echoed escaped.
fn check_delete(row: &BundleRow, confirm: &str) -> Result<(), FleetError> {
    let label = format!("{}@{}", row.name, row.version);
    if label != confirm {
        return Err(FleetError::Request(format!(
            "--confirm does not match bundle {}, which is {}",
            row.id,
            cell(&label, SHOWN_MAX)
        )));
    }
    if row.deleted_at.is_some() {
        return Err(FleetError::Request(format!(
            "bundle {} ({}) is already deleted",
            row.id,
            cell(&label, SHOWN_MAX)
        )));
    }
    Ok(())
}

/// Reads the bundle first, checks `--confirm` against what the server says, and only then
/// deletes: a refusal never sends a write.
pub fn delete(args: DeleteArgs) -> anyhow::Result<ExitCode> {
    let access = Access::resolve(args.mgmt_url.as_deref())?;
    let client = access.connect()?;
    let row = find_bundle(args.id, |after| {
        let path = list_path(true, after);
        let body = client.send(&Request::get(&path).max_body(BODY_MAX))?;
        let value = parse_json(&body).map_err(|why| not_a_view(client.base_url(), &why))?;
        parse_view(&value).map_err(|why| not_a_view(client.base_url(), &why))
    })?;
    check_delete(&row, &args.confirm)?;
    let path = format!("{BUNDLES_PATH}/{}", row.id);
    client.send(&Request::write(Method::Delete, &path, DELETE_LOST_HINT).success(204))?;
    let mut out = std::io::stdout().lock();
    out.write_all(
        format!(
            "deleted bundle {}: {}\n",
            row.id,
            cell(&format!("{}@{}", row.name, row.version), SHOWN_MAX)
        )
        .as_bytes(),
    )
    .and_then(|()| out.flush())
    .context(crate::fleet::StdoutWrite(
        "the bundle was deleted, but the result could not be written to stdout",
    ))?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row_json(id: u64, name: &str, version: &str) -> Value {
        json!({
            "id": id, "name": name, "version": version, "chip": null, "artifacts": 1,
            "sizeBytes": null, "sha256": null, "createdAt": 1_795_342_500_000u64,
            "boundTarget": null, "deletedAt": null, "assignedTo": 0, "installedOn": 0,
            "openActions": 0, "rollouts": 0, "downgrade": false, "deletable": true,
            "blockedBy": []
        })
    }

    fn view_json(rows: Vec<Value>, next_after: Option<u64>) -> Value {
        json!({
            "now": 1_795_342_530_000u64, "usedBytes": 1_500_000, "maxBytes": 104_857_600,
            "count": 3, "maxCount": 64, "total": 3, "nextAfter": next_after, "bundles": rows
        })
    }

    #[test]
    fn the_paths_are_built_from_the_wire_names() {
        assert_eq!(list_path(false, None), "/rest/v1/fleet/bundles?limit=1000");
        assert_eq!(
            list_path(true, None),
            "/rest/v1/fleet/bundles?limit=1000&deleted=true"
        );
        assert_eq!(
            list_path(true, Some(7)),
            "/rest/v1/fleet/bundles?limit=1000&deleted=true&after=7"
        );
        assert_eq!(
            list_path(false, Some(20)),
            "/rest/v1/fleet/bundles?limit=1000&after=20"
        );
    }

    #[test]
    fn the_bundle_table_lines_up_and_carries_every_column() {
        let mut live = row_json(12, "clock-1.2", "1.2.0");
        live["chip"] = json!("esp32c6");
        live["sizeBytes"] = json!(1_048_576);
        live["sha256"] = json!("0123456789abcdef".repeat(4));
        live["boundTarget"] = json!("dev-a1");
        live["assignedTo"] = json!(2);
        live["installedOn"] = json!(1);
        live["deletable"] = json!(false);
        live["blockedBy"] = json!(["assigned", "last_installed"]);
        let mut gone = row_json(9, "old-0.9", "0.9.0");
        gone["deletedAt"] = json!(1_795_342_520_000u64);
        gone["deletable"] = json!(false);
        gone["artifacts"] = json!(0);
        let view = parse_view(&view_json(
            vec![live, row_json(10, "gen-1", "1.0.0"), gone],
            None,
        ))
        .expect("view");
        let expected = "\
server now: 2026-11-22T10:15:30Z   used: 1500000/104857600 bytes   count: 3/64   total: 3
ID  NAME       VERSION  CHIP     SIZE     SHA256        CREATED               TARGET  STATE    REFS         DELETABLE
12  clock-1.2  1.2.0    esp32c6  1048576  0123456789ab  2026-11-22T10:15:00Z  dev-a1  live     2a 1i 0o 0r  assigned,last_installed
10  gen-1      1.0.0    -        -        -             2026-11-22T10:15:00Z  -       live     0a 0i 0o 0r  yes
9   old-0.9    0.9.0    -        -        -             2026-11-22T10:15:00Z  -       deleted  0a 0i 0o 0r  -
";
        assert_eq!(render_table(&view), expected);
    }

    #[test]
    fn an_empty_listing_prints_only_the_summary_line() {
        let view = parse_view(&view_json(vec![], None)).expect("view");
        assert_eq!(
            render_table(&view),
            "server now: 2026-11-22T10:15:30Z   used: 1500000/104857600 bytes   count: 3/64   total: 3\n"
        );
    }

    #[test]
    fn hostile_bundle_strings_cannot_reach_the_terminal_raw() {
        let mut b = row_json(1, "n\u{1b}[2Jame", "\u{202e}1.0");
        b["chip"] = json!("c\u{9b}2J");
        b["sha256"] = json!(format!("\u{7}{}", "f".repeat(100)));
        b["boundTarget"] = json!("t\nx");
        let long = row_json(2, &"n".repeat(300), "1");
        let view = parse_view(&view_json(vec![b, long], None)).expect("view");
        let out = render_table(&view);
        assert!(
            out.chars()
                .all(|c| c == '\n' || !crate::fleet::text::is_hostile(c))
        );
        assert_eq!(out.lines().count(), 4, "no cell may add a line");
        assert!(out.contains("n\\u{1b}[2Jame"));
        assert!(out.contains("\\u{7}ff"));
        assert!(out.lines().all(|l| l.chars().count() < 320));
    }

    #[test]
    fn a_blocked_by_reason_outside_the_closed_set_is_refused_without_the_value() {
        let mut b = row_json(1, "a", "1");
        b["blockedBy"] = json!(["assigned", "hostile\u{1b}[2J"]);
        let e = parse_view(&view_json(vec![b], None)).expect_err("unknown reason");
        assert!(e.contains("blockedBy"), "{e}");
        assert!(!e.contains("hostile"), "{e}");
    }

    #[test]
    fn a_row_or_summary_field_of_the_wrong_type_is_refused() {
        let mut b = row_json(1, "a", "1");
        b["id"] = json!("one");
        assert!(parse_view(&view_json(vec![b], None)).is_err());
        let mut v = view_json(vec![], None);
        v["total"] = json!(-1);
        assert!(parse_view(&v).is_err());
        assert!(parse_view(&json!({"now": 1})).is_err());
        assert!(parse_view(&json!([])).is_err());
    }

    fn pager(
        pages: Vec<(u64, Option<u64>)>,
    ) -> impl FnMut(Option<u64>) -> Result<String, FleetError> {
        // (id of the one row, nextAfter) per call, in order; the asked cursors are recorded.
        let mut calls = 0usize;
        move |_after| {
            let (id, next) = pages.get(calls).copied().unwrap_or((0, None));
            calls += 1;
            Ok(view_json(vec![row_json(id, "n", "1")], next).to_string())
        }
    }

    #[test]
    fn the_listing_merges_every_page_in_order_and_ends_without_a_cursor() {
        let mut asked = Vec::new();
        let mut inner = pager(vec![(30, Some(20)), (20, Some(7)), (7, None)]);
        let listing = whole_listing("https://x", |after| {
            asked.push(after);
            inner(after)
        })
        .expect("listing");
        assert_eq!(asked, vec![None, Some(20), Some(7)]);
        let ids: Vec<u64> = listing.view.bundles.iter().map(|b| b.id).collect();
        assert_eq!(ids, vec![30, 20, 7]);
        assert_eq!(listing.view.next_after, None);
        assert_eq!(listing.document["nextAfter"], Value::Null);
        assert_eq!(
            listing.document["bundles"].as_array().map(Vec::len),
            Some(3)
        );
        // The summary is the first page's.
        assert_eq!(listing.document["usedBytes"], json!(1_500_000));
    }

    #[test]
    fn an_endless_chain_stops_at_the_page_cap_and_says_so() {
        let mut calls = 0usize;
        let e = whole_listing("https://x", |_| {
            calls += 1;
            Ok(view_json(
                vec![row_json(calls as u64, "n", "1")],
                Some(1000 - calls as u64),
            )
            .to_string())
        })
        .map(|_| ())
        .expect_err("past the cap");
        assert_eq!(calls, MAX_PAGES);
        assert!(e.to_string().contains("not shown cut"), "{e}");
        assert_eq!(e.exit_code(), 1);
    }

    #[test]
    fn a_repeated_cursor_is_refused() {
        let e = whole_listing("https://x", |_| {
            Ok(view_json(vec![row_json(5, "n", "1")], Some(5)).to_string())
        })
        .map(|_| ())
        .expect_err("same cursor");
        assert!(e.to_string().contains("repeats nextAfter 5"), "{e}");
    }

    #[test]
    fn a_page_that_is_not_a_view_names_the_url_and_the_field_only() {
        let e = whole_listing("https://x", |_| Ok("<html>hostile</html>".into()))
            .map(|_| ())
            .expect_err("not JSON");
        let text = e.to_string();
        assert!(
            text.starts_with("https://x did not send a fleet bundle view ("),
            "{text}"
        );
        assert!(!text.contains("hostile"), "{text}");
    }
}
