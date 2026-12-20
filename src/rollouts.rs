//! `fleet rollouts`: staged rollouts of the standard hawkBit Management API.
//!
//! This module reads: `list` (`GET /rest/v1/rollouts`) and `show` (`GET .../{id}` and
//! `.../{id}/deploygroups`). `rollouts/control.rs` holds `start`, `pause` and `resume`.
//! Everything the server sends is untrusted: escaped before it is cut, and a state outside the
//! closed sets below is an error that does not echo it (ADR-008). Output is built whole and
//! printed once, so a bad row prints nothing.

pub(crate) mod control;
pub(crate) mod create;

use std::io::Write as _;
use std::process::ExitCode;

use anyhow::Context as _;
use serde_json::Value;

use crate::actions::MAX_PAGES;
use crate::actions::{merged_document, parse_content_page, sorted_newest_first};
use crate::devices::format_utc;
use crate::fleet::text::{cell, grid, terminal_safe_json};
use crate::fleet::view::{Fields, name_in};
use crate::fleet::{Access, Client, FleetError, Page, PageStatus, StdoutWrite};

const NAME_MAX: usize = 64;
const EMPTY: &str = "-";

/// Every rollout state of a stock hawkBit. Any other value is an error.
pub(crate) const ROLLOUT_STATES: [&str; 12] = [
    "creating",
    "ready",
    "paused",
    "starting",
    "stopped",
    "running",
    "finished",
    "deleting",
    "deleted",
    "waiting_for_approval",
    "approval_denied",
    "scheduled",
];
/// Every group state of a stock hawkBit.
pub(crate) const GROUP_STATES: [&str; 5] = ["ready", "scheduled", "running", "finished", "error"];
const SUCCESS_ACTIONS: [&str; 2] = ["NEXTGROUP", "PAUSE"];
/// Keys of `totalTargetsPerStatus`, in the order of the `show` columns.
const COUNT_KEYS: [&str; 6] = [
    "notstarted",
    "scheduled",
    "running",
    "finished",
    "error",
    "cancelled",
];
/// Index of `finished` in `COUNT_KEYS`.
const FINISHED_COUNT: usize = 3;
/// Index of `error` in `COUNT_KEYS`.
const ERROR_COUNT: usize = 4;

pub struct ListArgs {
    pub json: bool,
    pub mgmt_url: Option<String>,
}

pub struct ShowArgs {
    pub id: u64,
    pub mgmt_url: Option<String>,
}

// ---- wire -----------------------------------------------------------------------------------

pub(crate) fn rollout_path(id: u64) -> String {
    format!("/rest/v1/rollouts/{id}")
}

fn unknown_rollout(id: u64) -> FleetError {
    FleetError::Request(format!(
        "the fleet backend does not know rollout {id}; check the id (HTTP 404)"
    ))
}

fn status_hook(status: u16) -> Result<PageStatus, FleetError> {
    Ok(if status == 204 {
        PageStatus::Empty
    } else {
        PageStatus::Check
    })
}

// ---- parsing --------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rollout {
    pub id: u64,
    pub name: String,
    pub state: &'static str,
    pub set: Option<u64>,
    pub kind: Option<String>,
    pub groups: Option<u64>,
    pub targets: Option<u64>,
    pub created: Option<i64>,
}

/// One rollout row. `id` and `name` are required and `status` must be a known state; the rest
/// is tolerant and shows as `-`.
pub(crate) fn parse_rollout(v: &Value) -> Result<Rollout, String> {
    let id = Fields::of(v, "a rollout")?.u64("id")?;
    let f = Fields::of(v, format!("rollout {id}"))?;
    let name = f.str("name")?.to_string();
    let state = f.one_of("status", &ROLLOUT_STATES)?;
    let num = |key: &str| v.get(key).and_then(Value::as_u64);
    Ok(Rollout {
        id,
        name,
        state,
        set: num("distributionSetId"),
        kind: v.get("type").and_then(Value::as_str).map(str::to_string),
        groups: num("totalGroups"),
        targets: num("totalTargets"),
        created: v.get("createdAt").and_then(Value::as_i64),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Group {
    pub id: Option<u64>,
    pub name: String,
    pub state: &'static str,
    pub total: Option<u64>,
    /// In the order of `COUNT_KEYS`.
    pub counts: [Option<u64>; 6],
    pub success: Option<u8>,
    pub error_limit: Option<u8>,
    pub on_success: Option<&'static str>,
}

/// A threshold condition's `expression`: a string of a number from 0 to 100, or absent.
fn expression(v: &Value, key: &str, at: &str) -> Result<Option<u8>, String> {
    let Some(condition) = v.get(key).filter(|c| !c.is_null()) else {
        return Ok(None);
    };
    let f = Fields::of(condition, format!("{at}: {key}"))?;
    let Some(text) = f.opt_str("expression")? else {
        return Ok(None);
    };
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits
        .then(|| text.parse::<u8>().ok().filter(|n| *n <= 100))
        .flatten()
        .map(Some)
        .ok_or_else(|| format!("{at}: {key} \"expression\" is not a number from 0 to 100"))
}

pub(crate) fn parse_group(v: &Value) -> Result<Group, String> {
    let at = match v.get("id").and_then(Value::as_u64) {
        Some(id) => format!("group {id}"),
        None => "a group".to_string(),
    };
    let f = Fields::of(v, at.clone())?;
    let name = f.str("name")?.to_string();
    let state = f.one_of("status", &GROUP_STATES)?;
    let total = f.opt_u64("totalTargets")?;
    let mut counts = [None; 6];
    if let Some(per) = v.get("totalTargetsPerStatus").filter(|p| !p.is_null()) {
        let per = Fields::of(per, format!("{at}: totalTargetsPerStatus"))?;
        for (slot, key) in counts.iter_mut().zip(COUNT_KEYS) {
            *slot = per.opt_u64(key)?;
        }
    }
    let on_success = match v.get("successAction").filter(|a| !a.is_null()) {
        None => None,
        Some(action) => {
            let at = format!("{at}: successAction");
            Fields::of(action, at.clone())?
                .opt_str("action")?
                .map(|a| {
                    name_in(
                        &Value::from(a),
                        &format!("{at} \"action\""),
                        &SUCCESS_ACTIONS,
                    )
                })
                .transpose()?
        }
    };
    Ok(Group {
        id: v.get("id").and_then(Value::as_u64),
        name,
        state,
        total,
        counts,
        success: expression(v, "successCondition", &at)?,
        error_limit: expression(v, "errorCondition", &at)?,
        on_success,
    })
}

/// Groups in id order (not the server's), those without an id last, in server order.
pub(crate) fn parse_groups(items: &[Value]) -> Result<Vec<Group>, String> {
    let mut groups = items
        .iter()
        .map(parse_group)
        .collect::<Result<Vec<_>, _>>()?;
    groups.sort_by_key(|g| g.id.unwrap_or(u64::MAX));
    Ok(groups)
}

impl Group {
    /// `(errors, targets, limit)` when this group is over its error limit. The comparison is
    /// `errors * 100 > limit * targets`, in `u128` so a hostile count cannot wrap it.
    pub(crate) fn halted(&self) -> Option<(u64, u64, u8)> {
        let (errors, total, limit) = (self.counts[ERROR_COUNT]?, self.total?, self.error_limit?);
        (u128::from(errors) * 100 > u128::from(limit) * u128::from(total))
            .then_some((errors, total, limit))
    }

    /// Whether the success condition holds: `finished * 100 >= threshold * targets`, in `u128`
    /// like `halted`. `None` when the finished count, the target count or the threshold is
    /// absent: the caller must not guess.
    pub(crate) fn success_met(&self) -> Option<bool> {
        let (finished, total, threshold) =
            (self.counts[FINISHED_COUNT]?, self.total?, self.success?);
        Some(u128::from(finished) * 100 >= u128::from(threshold) * u128::from(total))
    }
}

// ---- reading --------------------------------------------------------------------------------

/// `GET /rest/v1/rollouts/{id}`, parsed. A 404 is "does not know rollout".
pub(crate) fn fetch_rollout(client: &Client, id: u64) -> Result<Rollout, FleetError> {
    let path = rollout_path(id);
    let (status, body) = client.get(&path)?;
    if status == 404 {
        return Err(unknown_rollout(id));
    }
    client.check_status(&path, status)?;
    let value = crate::fleet::view::parse_json(&body)
        .map_err(|why| FleetError::Request(format!("GET {path}: {why}")))?;
    let row =
        parse_rollout(&value).map_err(|why| FleetError::Request(format!("GET {path}: {why}")))?;
    if row.id != id {
        return Err(FleetError::Request(format!(
            "GET {path}: the answer is for another rollout"
        )));
    }
    Ok(row)
}

/// Every group of a rollout, in id order.
pub(crate) fn fetch_groups(client: &Client, id: u64) -> Result<Vec<Group>, FleetError> {
    let resource = format!("{}/deploygroups", rollout_path(id));
    let (items, _date) = client.paged_with(
        &resource,
        ("group", "groups"),
        MAX_PAGES,
        |status| {
            if status == 404 {
                Err(unknown_rollout(id))
            } else {
                status_hook(status)
            }
        },
        |body| Ok(parse_content_page(body)?.0),
    )?;
    parse_groups(&items).map_err(|why| FleetError::Request(format!("GET {resource}: {why}")))
}

// ---- output ---------------------------------------------------------------------------------

fn opt_num(n: Option<u64>) -> String {
    n.map_or_else(|| EMPTY.to_string(), |n| n.to_string())
}

fn render_list(rows: &[Rollout]) -> String {
    let mut table: Vec<Vec<String>> = vec![
        ["ID", "NAME", "STATE", "SET", "CREATED"]
            .map(str::to_string)
            .to_vec(),
    ];
    for r in rows {
        table.push(vec![
            r.id.to_string(),
            cell(&r.name, NAME_MAX),
            r.state.to_string(),
            opt_num(r.set),
            format_utc(r.created),
        ]);
    }
    grid(&table)
}

fn percent(prefix: &str, n: Option<u8>) -> String {
    n.map_or_else(|| EMPTY.to_string(), |n| format!("{prefix}{n}%"))
}

pub(crate) fn render_show(r: &Rollout, groups: &[Group]) -> String {
    let mut out = format!(
        "rollout {}: {} ({})\nset: {}  type: {}  groups: {}  targets: {}  created: {}\n",
        r.id,
        cell(&r.name, NAME_MAX),
        r.state,
        opt_num(r.set),
        r.kind
            .as_deref()
            .filter(|k| !k.is_empty())
            .map_or_else(|| EMPTY.to_string(), |k| cell(k, 32)),
        opt_num(r.groups),
        opt_num(r.targets),
        format_utc(r.created),
    );
    let mut table: Vec<Vec<String>> = vec![
        [
            "GROUP",
            "STATE",
            "TARGETS",
            "NOTSTARTED",
            "SCHEDULED",
            "RUNNING",
            "FINISHED",
            "ERROR",
            "CANCELLED",
            "SUCCESS",
            "ERROR-LIMIT",
            "ON-SUCCESS",
        ]
        .map(str::to_string)
        .to_vec(),
    ];
    for g in groups {
        let mut row = vec![
            cell(&g.name, NAME_MAX),
            g.state.to_string(),
            opt_num(g.total),
        ];
        row.extend(g.counts.iter().map(|c| opt_num(*c)));
        row.push(percent(">=", g.success));
        row.push(percent(">", g.error_limit));
        row.push(g.on_success.unwrap_or(EMPTY).to_string());
        table.push(row);
    }
    out.push_str(&grid(&table));
    for g in groups {
        if let Some((errors, total, limit)) = g.halted() {
            out.push_str(&format!(
                "halted: group {} has {errors} of {total} devices in error, more than its limit of {limit}%\n",
                cell(&g.name, NAME_MAX)
            ));
        }
    }
    out
}

/// Writes `text` to stdout in one go.
pub(crate) fn print(text: &str) -> anyhow::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .context(StdoutWrite("failed to write the rollout output to stdout"))
}

// ---- commands -------------------------------------------------------------------------------

fn list_text(client: &Client, json: bool) -> Result<String, FleetError> {
    let mut head = None;
    let (items, _date) = client.paged_with(
        "/rest/v1/rollouts",
        ("rollout", "rollouts"),
        MAX_PAGES,
        status_hook,
        |body| {
            let (page, first_head): (Page<Value>, _) = parse_content_page(body)?;
            head.get_or_insert(first_head);
            Ok(page)
        },
    )?;
    // Every row is checked before anything is shown, in both forms.
    let check = |items: &[Value]| -> Result<Vec<Rollout>, FleetError> {
        items
            .iter()
            .map(parse_rollout)
            .collect::<Result<_, _>>()
            .map_err(|why| FleetError::Request(format!("GET /rest/v1/rollouts: {why}")))
    };
    if json {
        check(&items)?;
        let pretty = serde_json::to_string_pretty(&merged_document(head, items)).map_err(|_| {
            FleetError::Request("the rollout list cannot be written as JSON".to_string())
        })?;
        let mut out = terminal_safe_json(&pretty);
        out.push('\n');
        return Ok(out);
    }
    Ok(render_list(&check(&sorted_newest_first(items))?))
}

pub fn list(args: ListArgs) -> anyhow::Result<ExitCode> {
    let client = Access::resolve(args.mgmt_url.as_deref())?.connect()?;
    print(&list_text(&client, args.json)?)?;
    Ok(ExitCode::SUCCESS)
}

fn show_text(client: &Client, id: u64) -> Result<String, FleetError> {
    let rollout = fetch_rollout(client, id)?;
    let groups = fetch_groups(client, id)?;
    Ok(render_show(&rollout, &groups))
}

pub fn show(args: ShowArgs) -> anyhow::Result<ExitCode> {
    let client = Access::resolve(args.mgmt_url.as_deref())?.connect()?;
    print(&show_text(&client, args.id)?)?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::test_client;
    use crate::fleet::tls_fake::{Reply, TlsFake};
    use serde_json::json;

    fn group(id: u64, name: &str, state: &str) -> Value {
        json!({
            "id": id, "name": name, "status": state, "totalTargets": 4,
            "totalTargetsPerStatus": {"running": 1, "notstarted": 2, "scheduled": 0,
                                       "cancelled": 0, "finished": 1, "error": 0},
            "successCondition": {"condition": "THRESHOLD", "expression": "100"},
            "errorCondition": {"condition": "THRESHOLD", "expression": "20"},
            "successAction": {"action": "NEXTGROUP"}
        })
    }

    #[test]
    fn all_twelve_rollout_states_and_five_group_states_parse() {
        for s in ROLLOUT_STATES {
            let r = parse_rollout(&json!({"id": 1, "name": "n", "status": s})).expect(s);
            assert_eq!(r.state, s);
        }
        for s in GROUP_STATES {
            assert_eq!(parse_group(&group(1, "g", s)).expect(s).state, s);
        }
    }

    #[test]
    fn an_unknown_state_is_an_error_that_does_not_echo_it() {
        let e = parse_rollout(&json!({"id": 3, "name": "n", "status": "HOSTILE\u{1b}[2J"}))
            .expect_err("unknown");
        assert_eq!(e, "rollout 3: \"status\" is not one of the known values");
        let e = parse_group(&group(2, "g", "bogus-state")).expect_err("unknown");
        assert!(!e.contains("bogus"), "{e}");
    }

    #[test]
    fn id_and_name_are_required() {
        assert!(parse_rollout(&json!({"name": "n", "status": "ready"})).is_err());
        assert!(parse_rollout(&json!({"id": 1, "status": "ready"})).is_err());
        assert!(parse_rollout(&json!({"id": "1", "name": "n", "status": "ready"})).is_err());
    }

    #[test]
    fn expressions_must_be_numbers_from_0_to_100_when_present() {
        let with = |e: Value| {
            let mut g = group(1, "g", "ready");
            g["errorCondition"] = json!({"condition": "THRESHOLD", "expression": e});
            parse_group(&g)
        };
        assert_eq!(with(json!("0")).expect("0").error_limit, Some(0));
        assert_eq!(with(json!("100")).expect("100").error_limit, Some(100));
        for bad in [json!("101"), json!("-1"), json!("x"), json!(""), json!(5)] {
            let e = with(bad).expect_err("bad");
            assert!(
                e.contains("not a number from 0 to 100") || e.contains("not a string"),
                "{e}"
            );
        }
        let mut g = group(1, "g", "ready");
        g["errorCondition"] = json!({"condition": "THRESHOLD"});
        g.as_object_mut().expect("o").remove("successCondition");
        let g = parse_group(&g).expect("absent is fine");
        assert_eq!((g.error_limit, g.success), (None, None));
    }

    #[test]
    fn counts_show_dash_when_absent_and_a_non_number_is_an_error() {
        let mut g = group(1, "g", "ready");
        g["totalTargetsPerStatus"] = json!({"running": 2});
        let g = parse_group(&g).expect("sparse");
        assert_eq!(g.counts, [None, None, Some(2), None, None, None]);
        let mut bad = group(1, "g", "ready");
        bad["totalTargetsPerStatus"]["running"] = json!("2");
        assert!(parse_group(&bad).is_err());
    }

    #[test]
    fn the_success_action_must_be_known() {
        let mut g = group(1, "g", "ready");
        g["successAction"] = json!({"action": "EXPLODE"});
        let e = parse_group(&g).expect_err("unknown action");
        assert!(!e.contains("EXPLODE"), "{e}");
    }

    #[test]
    fn list_table_golden_newest_first() {
        let rows: Vec<Rollout> = sorted_newest_first(vec![
            json!({"id": 2, "name": "wave-a", "status": "running", "distributionSetId": 7,
                   "createdAt": 1_795_342_500_000i64}),
            json!({"id": 10, "name": "wave\u{1b}b", "status": "ready"}),
        ])
        .iter()
        .map(|v| parse_rollout(v).expect("row"))
        .collect();
        let expected = "\
ID  NAME         STATE    SET  CREATED
10  wave\\u{1b}b  ready    -    -
2   wave-a       running  7    2026-11-22T10:15:00Z
";
        assert_eq!(render_list(&rows), expected);
    }

    fn rollout() -> Rollout {
        parse_rollout(&json!({"id": 5, "name": "wave-a", "status": "paused",
            "distributionSetId": 7, "type": "forced", "totalGroups": 2, "totalTargets": 8,
            "createdAt": 1_795_342_500_000i64}))
        .expect("rollout")
    }

    #[test]
    fn show_table_golden_with_the_halted_line() {
        let mut halted = group(2, "rest", "scheduled");
        halted["totalTargetsPerStatus"]["error"] = json!(1);
        halted["errorCondition"]["expression"] = json!("20");
        let groups = parse_groups(&[halted, group(1, "canary", "running")]).expect("groups");
        let expected = "\
rollout 5: wave-a (paused)
set: 7  type: forced  groups: 2  targets: 8  created: 2026-11-22T10:15:00Z
GROUP   STATE      TARGETS  NOTSTARTED  SCHEDULED  RUNNING  FINISHED  ERROR  CANCELLED  SUCCESS  ERROR-LIMIT  ON-SUCCESS
canary  running    4        2           0          1        1         0      0          >=100%   >20%         NEXTGROUP
rest    scheduled  4        2           0          1        1         1      0          >=100%   >20%         NEXTGROUP
halted: group rest has 1 of 4 devices in error, more than its limit of 20%
";
        assert_eq!(render_show(&rollout(), &groups), expected);
    }

    #[test]
    fn groups_are_ordered_by_id_not_by_the_servers_order() {
        let groups = parse_groups(&[
            group(9, "c", "ready"),
            group(2, "a", "ready"),
            group(5, "b", "ready"),
        ])
        .expect("groups");
        let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[test]
    fn the_halt_arithmetic_cannot_overflow() {
        let mut g = parse_group(&group(1, "g", "running")).expect("g");
        g.total = Some(u64::MAX);
        g.counts[ERROR_COUNT] = Some(u64::MAX);
        g.error_limit = Some(100);
        assert_eq!(g.halted(), None, "100% of everything is not over 100%");
        g.error_limit = Some(99);
        assert_eq!(g.halted(), Some((u64::MAX, u64::MAX, 99)));
        g.total = Some(0);
        g.error_limit = Some(0);
        g.counts[ERROR_COUNT] = Some(1);
        assert!(g.halted().is_some());
        g.counts[ERROR_COUNT] = Some(0);
        assert!(g.halted().is_none(), "strictly more than");
    }

    fn backend(rollouts: Vec<Value>, groups: Vec<Value>) -> TlsFake {
        TlsFake::with(Default::default(), move |rec| {
            let path = rec.target.split('?').next().unwrap_or_default();
            let page = |all: &Vec<Value>| {
                Reply::ok(
                    &json!({"size": all.len(), "total": all.len(), "content": all}).to_string(),
                )
            };
            match path {
                "/rest/v1/rollouts" => page(&rollouts),
                "/rest/v1/rollouts/5/deploygroups" => page(&groups),
                "/rest/v1/rollouts/5" => {
                    Reply::ok(&json!({"id": 5, "name": "wave-a", "status": "paused"}).to_string())
                }
                _ => Reply::status(404, ""),
            }
        })
    }

    #[test]
    fn list_keeps_server_order_in_json_and_checks_every_row_first() {
        let rows = vec![
            json!({"id": 1, "name": "a", "status": "ready"}),
            json!({"id": 9, "name": "b", "status": "bogus"}),
        ];
        let fake = backend(rows.clone(), vec![]);
        let client = test_client(&fake).expect("client");
        for json in [false, true] {
            let e = list_text(&client, json).expect_err("unknown state");
            assert!(!e.to_string().contains("bogus"), "{e}");
        }
        let fake = backend(
            vec![
                rows[0].clone(),
                json!({"id": 9, "name": "b", "status": "ready"}),
            ],
            vec![],
        );
        let client = test_client(&fake).expect("client");
        let doc: Value =
            serde_json::from_str(&list_text(&client, true).expect("json")).expect("json");
        assert_eq!(doc["content"][0]["id"], json!(1), "server order");
        let table = list_text(&client, false).expect("table");
        assert!(
            table.lines().nth(1).is_some_and(|l| l.starts_with("9 ")),
            "{table}"
        );
    }

    #[test]
    fn show_prints_nothing_when_a_group_is_unknown() {
        let fake = backend(vec![], vec![group(1, "g", "weird")]);
        let client = test_client(&fake).expect("client");
        assert!(show_text(&client, 5).is_err());
    }

    #[test]
    fn an_unknown_rollout_is_named_in_one_message() {
        let fake = backend(vec![], vec![]);
        let client = test_client(&fake).expect("client");
        for result in [
            show_text(&client, 6),
            fetch_groups(&client, 6).map(|_| String::new()),
        ] {
            let e = result.expect_err("404");
            assert_eq!(
                e.to_string(),
                "the fleet backend does not know rollout 6; check the id (HTTP 404)"
            );
            assert_eq!(e.exit_code(), 1);
        }
    }
}
