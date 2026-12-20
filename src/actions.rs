//! `fleet actions`: a device's actions, or one action's status history, read-only.
//!
//! Two standard hawkBit Management routes, `GET /rest/v1/targets/{id}/actions` and
//! `.../actions/{aid}/status`, paged with `offset` and `limit` only. Everything the server sends
//! is untrusted: it is escaped before it is cut, and `--json` goes through the same terminal-safe
//! path as `devices --json`. Only `content` is required of an answer, so a plain hawkBit and the
//! fleet backend both work; a field that is absent or of the wrong type shows as `-`.

use std::cmp::Reverse;
use std::io::Write as _;
use std::process::ExitCode;

use anyhow::Context as _;
use serde_json::{Map, Value};

use crate::devices::{closing_code, format_utc};
use crate::fleet::text::{cell, grid, terminal_safe_json};
use crate::fleet::{Access, FleetError, Page, PageStatus, StdoutWrite, encode_path_segment};

/// More pages than this is an error, never a cut list: a cut list reads as complete.
/// Deliberately below `fleet::MAX_PAGES`; the help text's "20 pages" is this value.
pub(crate) const MAX_PAGES: usize = 20;
/// A status message longer than this is cut in the table (never in `--json`).
const MESSAGE_MAX: usize = 200;
/// Column caps, in characters after escaping.
const ID_MAX: usize = 20;
const STATUS_MAX: usize = 32;
const TYPE_MAX: usize = 32;
const EMPTY: &str = "-";

pub struct ActionsArgs {
    pub device: String,
    pub action: Option<u64>,
    pub json: bool,
    pub mgmt_url: Option<String>,
}

// ---- wire -----------------------------------------------------------------------------------

/// The list route, or the status route of one action. The device id is encoded as one segment.
fn resource(device: &str, action: Option<u64>) -> String {
    let base = format!("/rest/v1/targets/{}/actions", encode_path_segment(device));
    match action {
        Some(id) => format!("{base}/{id}/status"),
        None => base,
    }
}

/// The page's HTTP status before it is checked: 204 is an empty list; 404 is an unknown device
/// (list form) or an unknown device or action (`--action` form), named in one message.
fn on_status(device: &str, action: Option<u64>, status: u16) -> Result<PageStatus, FleetError> {
    match (status, action) {
        (204, _) => Ok(PageStatus::Empty),
        (404, None) => Err(FleetError::UnknownDevice(device.to_string())),
        (404, Some(id)) => Err(FleetError::Request(format!(
            "the fleet backend does not know action {id} of device {device:?} (or the device); check the ids (HTTP 404)"
        ))),
        _ => Ok(PageStatus::Check),
    }
}

/// One page (`content`, optional `total`). Returns the page and the answer's top-level object
/// with `content` emptied in place, so the merged `--json` keeps the first page's keys (serde_json writes them sorted).
pub(crate) fn parse_content_page(body: &str) -> Result<(Page<Value>, Map<String, Value>), String> {
    let json: Value = serde_json::from_str(body).map_err(|_| "the answer is not valid JSON")?;
    let Value::Object(mut head) = json else {
        return Err("the answer has no \"content\" list".to_string());
    };
    let items = match head.get_mut("content") {
        Some(Value::Array(content)) => std::mem::take(content),
        _ => return Err("the answer has no \"content\" list".to_string()),
    };
    let page = Page {
        count: items.len(),
        total: head.get("total").and_then(Value::as_u64),
        first: items.first().cloned(),
        items,
    };
    Ok((page, head))
}

/// The server's document re-serialised: the first page's keys (sorted, as in `fleet devices
/// --json`), `content` joined over all pages in server order, `size` recounted. Without any page (a 204) it is `{"content":[],"size":0,"total":0}`.
pub(crate) fn merged_document(head: Option<Map<String, Value>>, items: Vec<Value>) -> Value {
    let mut doc = head.unwrap_or_else(|| {
        let mut m = Map::new();
        m.insert("total".to_string(), Value::from(0u64));
        m
    });
    doc.insert("size".to_string(), Value::from(items.len() as u64));
    doc.insert("content".to_string(), Value::Array(items));
    Value::Object(doc)
}

fn render_json(document: &Value) -> Result<String, FleetError> {
    let pretty = serde_json::to_string_pretty(document).map_err(|_| {
        FleetError::Request("the action list cannot be written as JSON".to_string())
    })?;
    let mut out = terminal_safe_json(&pretty);
    out.push('\n');
    Ok(out)
}

// ---- table ----------------------------------------------------------------------------------

/// The id as a number when it is one: a JSON integer, or a string of digits only.
fn numeric_id(action: &Value) -> Option<i128> {
    match &action["id"] {
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from)),
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse().ok()
        }
        _ => None,
    }
}

/// Highest numeric id first; rows without a numeric id follow, in server order. Stable.
pub(crate) fn sorted_newest_first(items: Vec<Value>) -> Vec<Value> {
    let (mut numeric, other): (Vec<Value>, Vec<Value>) =
        items.into_iter().partition(|a| numeric_id(a).is_some());
    numeric.sort_by_key(|a| Reverse(numeric_id(a)));
    numeric.extend(other);
    numeric
}

fn id_cell(entry: &Value) -> String {
    match &entry["id"] {
        Value::Number(n) => cell(&n.to_string(), ID_MAX),
        Value::String(s) if !s.is_empty() => cell(s, ID_MAX),
        _ => EMPTY.to_string(),
    }
}

fn text_cell(value: &Value, max: usize) -> String {
    match value.as_str() {
        Some(s) if !s.is_empty() => cell(s, max),
        _ => EMPTY.to_string(),
    }
}

fn number_cell(code: Option<i64>) -> String {
    code.map_or_else(|| EMPTY.to_string(), |c| c.to_string())
}

fn time_cell(value: &Value) -> String {
    format_utc(value.as_i64())
}

/// `ID STATUS CODE CREATED MODIFIED`, one row per action, in the order given. Header only for
/// no actions.
fn render_actions(actions: &[Value]) -> String {
    let mut table: Vec<Vec<String>> = vec![
        ["ID", "STATUS", "CODE", "CREATED", "MODIFIED"]
            .map(str::to_string)
            .to_vec(),
    ];
    for a in actions {
        table.push(vec![
            id_cell(a),
            text_cell(&a["status"], STATUS_MAX),
            number_cell(closing_code(a)),
            time_cell(&a["createdAt"]),
            time_cell(&a["lastModifiedAt"]),
        ]);
    }
    grid(&table)
}

/// A status entry's messages, each escaped and cut at `MESSAGE_MAX`, joined by `; `. Entries
/// that are not strings are skipped; nothing left is `-`.
fn messages_cell(entry: &Value) -> String {
    let joined = entry["messages"]
        .as_array()
        .map(|all| {
            all.iter()
                .filter_map(Value::as_str)
                .map(|m| cell(m, MESSAGE_MAX))
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    if joined.is_empty() {
        EMPTY.to_string()
    } else {
        joined
    }
}

/// `ID TYPE CODE REPORTED MESSAGES`, one row per status entry, in server order. The code is
/// blank when the entry has none; a code that is there but not an integer is `-`.
fn render_status(entries: &[Value]) -> String {
    let mut table: Vec<Vec<String>> = vec![
        ["ID", "TYPE", "CODE", "REPORTED", "MESSAGES"]
            .map(str::to_string)
            .to_vec(),
    ];
    for e in entries {
        let code = match e.get("code") {
            None => String::new(),
            Some(c) => number_cell(c.as_i64()),
        };
        table.push(vec![
            id_cell(e),
            text_cell(&e["type"], TYPE_MAX),
            code,
            time_cell(&e["reportedAt"]),
            messages_cell(e),
        ]);
    }
    grid(&table)
}

// ---- command --------------------------------------------------------------------------------

/// Reads the whole list first, then prints once: a failure on page 3 prints nothing. Failures
/// go to stderr with the exit codes of `FleetError`.
pub fn actions(args: ActionsArgs) -> anyhow::Result<ExitCode> {
    let access = Access::resolve(args.mgmt_url.as_deref())?;
    let client = access.connect()?;
    let noun = match args.action {
        Some(_) => ("status entry", "status entries"),
        None => ("action", "actions"),
    };
    let mut head: Option<Map<String, Value>> = None;
    let (items, _date) = client.paged_with(
        &resource(&args.device, args.action),
        noun,
        MAX_PAGES,
        |status| on_status(&args.device, args.action, status),
        |body| {
            let (page, first_head) = parse_content_page(body)?;
            head.get_or_insert(first_head);
            Ok(page)
        },
    )?;
    let text = if args.json {
        render_json(&merged_document(head, items))?
    } else if args.action.is_some() {
        render_status(&items)
    } else {
        render_actions(&sorted_newest_first(items))
    };
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .context(StdoutWrite("failed to write the actions to stdout"))?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn routes_encode_the_device_and_name_the_action() {
        assert_eq!(resource("dev-a1", None), "/rest/v1/targets/dev-a1/actions");
        assert_eq!(
            resource("urn:x@y", Some(5)),
            "/rest/v1/targets/urn%3Ax%40y/actions/5/status"
        );
    }

    #[test]
    fn a_204_is_an_empty_list_and_a_404_names_what_is_unknown() {
        assert_eq!(on_status("d", None, 204).expect("ok"), PageStatus::Empty);
        assert_eq!(on_status("d", Some(1), 204).expect("ok"), PageStatus::Empty);
        assert_eq!(on_status("d", None, 200).expect("ok"), PageStatus::Check);
        assert_eq!(on_status("d", None, 500).expect("ok"), PageStatus::Check);
        assert!(matches!(
            on_status("dev-a1", None, 404),
            Err(FleetError::UnknownDevice(d)) if d == "dev-a1"
        ));
        let e = on_status("dev-a1", Some(7), 404).expect_err("404");
        let text = e.to_string();
        assert!(
            text.contains("\"dev-a1\"") && text.contains("action 7"),
            "{text}"
        );
        assert_eq!(e.exit_code(), 1);
    }

    #[test]
    fn page_parsing_needs_content_and_tolerates_the_rest() {
        let (page, head) = parse_content_page(
            r#"{"size":2,"total":5,"extra":true,"content":[{"id":1},{"id":2}]}"#,
        )
        .expect("page");
        assert_eq!((page.count, page.total), (2, Some(5)));
        assert_eq!(page.first, Some(json!({"id": 1})));
        assert_eq!(
            head.keys().map(String::as_str).collect::<Vec<_>>(),
            ["content", "extra", "size", "total"]
        );
        let (page, _) = parse_content_page(r#"{"content":[],"total":"many"}"#).expect("page");
        assert_eq!((page.count, page.total, page.first), (0, None, None));
        for bad in [
            "nope",
            "[]",
            "{}",
            r#"{"content":{}}"#,
            r#"{"content":null}"#,
        ] {
            assert!(parse_content_page(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_table_sorts_by_numeric_id_highest_first_and_the_rest_follow_in_server_order() {
        let items = vec![
            json!({"id": 9, "tag": "a"}),
            json!({"id": "x", "tag": "b"}),
            json!({"id": 12, "tag": "c"}),
            json!({"tag": "d"}),
            json!({"id": "30", "tag": "e"}),
            json!({"id": 9, "tag": "f"}),
            json!({"id": null, "tag": "g"}),
            json!({"id": 100, "tag": "h"}),
        ];
        let tags: Vec<String> = sorted_newest_first(items)
            .iter()
            .map(|v| v["tag"].as_str().unwrap_or_default().to_string())
            .collect();
        // 100, 30, 12, then the two 9s in server order, then non-numeric ones in server order.
        assert_eq!(tags, ["h", "e", "c", "a", "f", "b", "d", "g"]);
    }

    #[test]
    fn merging_keeps_the_first_pages_keys_and_recounts_size() {
        let (page, head) =
            parse_content_page(r#"{"size":2,"total":3,"note":"x","content":[{"id":1},{"id":2}]}"#)
                .expect("page");
        let mut items = page.items;
        items.push(json!({"id": 3}));
        let doc = merged_document(Some(head), items);
        assert_eq!(
            doc,
            json!({"size": 3, "total": 3, "note": "x", "content": [{"id":1},{"id":2},{"id":3}]})
        );
        let keys: Vec<&String> = doc.as_object().expect("object").keys().collect();
        // serde_json sorts keys (no preserve_order in this binary), as `devices --json` does.
        assert_eq!(keys, ["content", "note", "size", "total"]);
    }

    #[test]
    fn no_page_at_all_merges_to_the_empty_document() {
        assert_eq!(
            merged_document(None, Vec::new()),
            json!({"content": [], "size": 0, "total": 0})
        );
    }

    #[test]
    fn json_output_is_terminal_safe_and_never_cut() {
        let long = "m".repeat(500);
        let doc = merged_document(
            None,
            vec![json!({"id": 1, "messages": [long, "a\u{1b}[2Jb\u{202e}"]})],
        );
        let out = render_json(&doc).expect("json");
        assert!(out.ends_with("}\n"));
        assert!(
            !out.contains('\u{1b}') && !out.contains('\u{202e}'),
            "{out:?}"
        );
        assert!(out.contains("\\u001b") && out.contains("\\u202e"));
        let back: Value = serde_json::from_str(&out).expect("still JSON");
        assert_eq!(back["content"][0]["messages"][0], json!("m".repeat(500)));
    }

    #[test]
    fn action_table_golden() {
        let actions = sorted_newest_first(vec![
            json!({"id": 3, "status": "finished", "lastStatusCode": 200,
                   "createdAt": 1_795_342_500_000i64, "lastModifiedAt": 1_795_342_520_000i64}),
            json!({"id": 5, "status": "error", "lastStatusCode": 50, "fleetClosingCode": 1004,
                   "createdAt": 1_795_342_400_000i64}),
            json!({"id": "7", "status": "running", "fleetClosingCode": null,
                   "lastStatusCode": 9}),
            json!({"status": "canceled"}),
        ]);
        let expected = "\
ID  STATUS    CODE  CREATED               MODIFIED
7   running   -     -                     -
5   error     1004  2026-11-22T10:13:20Z  -
3   finished  200   2026-11-22T10:15:00Z  2026-11-22T10:15:20Z
-   canceled  -     -                     -
";
        assert_eq!(render_actions(&actions), expected);
    }

    #[test]
    fn action_codes_follow_the_closing_code_rule() {
        let code = |json: &str| {
            let v: Value = serde_json::from_str(json).expect("json");
            render_actions(&[v])
                .lines()
                .nth(1)
                .map(tokens_owned)
                .unwrap_or_default()
        };
        fn tokens_owned(line: &str) -> Vec<String> {
            line.split_whitespace().map(str::to_string).collect()
        }
        // Closing code wins over lastStatusCode.
        assert_eq!(
            code(r#"{"id":1,"status":"e","lastStatusCode":5,"fleetClosingCode":7}"#)[2],
            "7"
        );
        // Null or wrong type: none, even with lastStatusCode.
        assert_eq!(
            code(r#"{"id":1,"status":"e","lastStatusCode":5,"fleetClosingCode":null}"#)[2],
            "-"
        );
        assert_eq!(
            code(r#"{"id":1,"status":"e","lastStatusCode":5,"fleetClosingCode":"7"}"#)[2],
            "-"
        );
        // Absent: lastStatusCode; neither: dash.
        assert_eq!(code(r#"{"id":1,"status":"e","lastStatusCode":5}"#)[2], "5");
        assert_eq!(code(r#"{"id":1,"status":"e"}"#)[2], "-");
    }

    #[test]
    fn an_empty_list_is_the_header_row_only() {
        assert_eq!(render_actions(&[]), "ID  STATUS  CODE  CREATED  MODIFIED\n");
        assert_eq!(render_status(&[]), "ID  TYPE  CODE  REPORTED  MESSAGES\n");
    }

    #[test]
    fn status_table_golden() {
        let entries = vec![
            json!({"id": 11, "type": "retrieved", "reportedAt": 1_795_342_500_000i64,
                   "messages": ["Target retrieved update action."]}),
            json!({"id": 12, "type": "download", "reportedAt": 1_795_342_510_000i64,
                   "messages": ["Target downloads app.bin", 7, null, "second"]}),
            json!({"id": "13", "type": "error", "code": 1004,
                   "reportedAt": 1_795_342_520_000i64, "messages": []}),
            json!({"type": "weird", "code": null, "messages": "not a list"}),
            json!({"id": 15, "type": "finished", "code": "200"}),
        ];
        let expected = "\
ID  TYPE       CODE  REPORTED              MESSAGES
11  retrieved        2026-11-22T10:15:00Z  Target retrieved update action.
12  download         2026-11-22T10:15:10Z  Target downloads app.bin; second
13  error      1004  2026-11-22T10:15:20Z  -
-   weird      -     -                     -
15  finished   -     -                     -
";
        assert_eq!(render_status(&entries), expected);
    }

    #[test]
    fn a_message_is_cut_at_200_characters_after_escaping_not_at_201() {
        let at_200 = "a".repeat(200);
        let at_201 = "a".repeat(201);
        assert_eq!(
            messages_cell(&json!({"messages": [at_200.clone()]})),
            at_200
        );
        let cut = messages_cell(&json!({"messages": [at_201]}));
        assert_eq!(cut.chars().count(), 200);
        assert!(cut.ends_with('…'));
        // The cut is of each message, then joined: both survive.
        let both = messages_cell(&json!({"messages": ["x".repeat(300), "tail"]}));
        assert!(both.ends_with("…; tail"), "{both}");
        // Escaping comes first: an escape is never cut in the middle.
        let hostile = messages_cell(&json!({"messages": ["\u{1b}[2J".repeat(100)]}));
        assert!(!hostile.contains('\u{1b}'));
        // The escape that would pass the budget is dropped whole: 22 groups of 9, then the ellipsis.
        assert_eq!(hostile.chars().count(), 199);
        assert!(hostile.ends_with("[2J…"), "{hostile}");
    }

    #[test]
    fn hostile_cells_cannot_reach_the_table_raw() {
        let table = render_status(&[json!({
            "id": "1\u{1b}[2J", "type": "t\u{202e}", "messages": ["a\nb\u{7}"]
        })]);
        assert!(
            !table.contains('\u{1b}') && !table.contains('\u{202e}'),
            "{table:?}"
        );
        assert_eq!(table.lines().count(), 2, "{table:?}");
    }

    #[test]
    fn identical_messages_are_not_deduplicated() {
        assert_eq!(
            messages_cell(&json!({"messages": ["same", "same"]})),
            "same; same"
        );
    }
}
