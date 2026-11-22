//! `fleet assign`: put a bundle on a device in seven steps, reading everything first.
//!
//! The steps, in this order, all against the standard hawkBit routes except the bundle read:
//! 1. the bundle row (`/rest/v1/fleet/bundles`, ADR-008): by id over the pages with deleted
//!    bundles, or without an id the one live bundle of that name and version;
//! 2. checks on the row: live, a chip, generic or bound to this device, `--confirm` equal;
//! 3. `GET /targets/{id}`: the device exists and has no open action;
//! 4. `GET /targets/{id}/attributes`: the device reported the chip of the bundle;
//! 5. `GET /distributionsets?q=...`: the set of this bundle, reused or created (`POST`);
//! 6. `POST /targets/{id}/assignedDS`: the assignment;
//! 7. `GET /targets/{id}/assignedDS`: the read-back.
//!
//! Every refusal comes from steps 1 to 5, before the first write. A write is never retried: a
//! lost answer ends in a hint to look at `fleet devices`. Server strings are echoed escaped.

use std::process::ExitCode;

use clap::CommandFactory as _;
use serde_json::{Value, json};

use super::{BODY_MAX, BundleRow, MAX_PAGES, SHOWN_MAX, find_bundle, list_path, parse_view};
use crate::cli::Cli;
use crate::fleet::text::{cell, terminal_safe_json};
use crate::fleet::view::{Fields, parse_json};
use crate::fleet::{
    Access, Client, FleetError, Method, Request, encode_path_segment, valid_controller_id,
};
use crate::targets::{STATUS_PENDING, get_target};

const SETS_PATH: &str = "/rest/v1/distributionsets";
/// The most sets one lookup may return; a `total` beyond what came back is refused.
const SETS_LIMIT: usize = 500;
/// The type of the distribution set the backend expects for a firmware bundle.
const SET_TYPE: &str = "os";
const LOST_HINT: &str =
    "the request may still have completed: check `fleet devices` before retrying";

pub struct AssignArgs {
    pub bundle_id: Option<u64>,
    pub target: Option<String>,
    pub confirm: String,
    pub json: bool,
    pub mgmt_url: Option<String>,
}

/// `--confirm <device>:<name>@<version>`, split at the first `:` and the last `@`.
#[derive(Debug, PartialEq, Eq)]
struct Confirm {
    device: String,
    name: String,
    version: String,
}

fn parse_confirm(s: &str) -> Option<Confirm> {
    let (device, rest) = s.split_once(':')?;
    let (name, version) = rest.rsplit_once('@')?;
    if device.is_empty() || name.is_empty() || version.is_empty() || !valid_controller_id(device) {
        return None;
    }
    Some(Confirm {
        device: device.to_string(),
        name: name.to_string(),
        version: version.to_string(),
    })
}

/// The usage checks, before any connection: texts name the option, never its value.
fn parse_args(args: &AssignArgs) -> Result<Confirm, &'static str> {
    let confirm = parse_confirm(&args.confirm).ok_or("--confirm is not valid")?;
    if let Some(target) = &args.target {
        if !valid_controller_id(target) {
            return Err("--target is not a valid controller id");
        }
        if *target != confirm.device {
            return Err("--target names another device than --confirm");
        }
    }
    Ok(confirm)
}

fn device_path(device: &str) -> String {
    format!("/rest/v1/targets/{}", encode_path_segment(device))
}

fn shown(s: &str) -> String {
    cell(s, SHOWN_MAX)
}

/// The row of this name and version among the live bundles. None or several are refused.
fn find_live(
    c: &Confirm,
    mut page: impl FnMut(Option<u64>) -> Result<super::BundleView, FleetError>,
) -> Result<BundleRow, FleetError> {
    let label = shown(&format!("{}@{}", c.name, c.version));
    let mut found: Vec<BundleRow> = Vec::new();
    let mut after = None;
    let mut complete = false;
    for _ in 0..MAX_PAGES {
        let view = page(after)?;
        found.extend(
            view.bundles
                .into_iter()
                .filter(|b| b.name == c.name && b.version == c.version && b.deleted_at.is_none()),
        );
        match view.next_after {
            None => {
                complete = true;
                break;
            }
            Some(next) if Some(next) == after => {
                return Err(FleetError::Request(
                    "the listing repeats a cursor and cannot be read completely: give the bundle id"
                        .to_string(),
                ));
            }
            Some(next) => after = Some(next),
        }
    }
    if !complete {
        return Err(FleetError::Request(format!(
            "the listing has more than {MAX_PAGES} pages: give the bundle id"
        )));
    }
    match found.len() {
        0 => Err(FleetError::Request(format!(
            "no live bundle {label}: check the name and version with `fleet bundles`"
        ))),
        1 => Ok(found.remove(0)),
        n => {
            let ids: Vec<String> = found.iter().map(|b| b.id.to_string()).collect();
            Err(FleetError::Request(format!(
                "{n} live bundles are {label} (ids {}): give the bundle id",
                ids.join(", ")
            )))
        }
    }
}

/// Step 2: the checks on the row itself.
fn check_bundle(row: &BundleRow, c: &Confirm) -> Result<(), FleetError> {
    let label = shown(&format!("{}@{}", row.name, row.version));
    if row.deleted_at.is_some() {
        return Err(FleetError::Request(format!(
            "bundle {} ({label}) is deleted",
            row.id
        )));
    }
    if row.chip.is_none() {
        return Err(FleetError::Request(format!(
            "bundle {} has no chip: refusing to assign it",
            row.id
        )));
    }
    if let Some(bound) = row.bound_target.as_deref().filter(|b| *b != c.device) {
        return Err(FleetError::Request(format!(
            "bundle {} is bound to another device ({}), not {}",
            row.id,
            shown(bound),
            c.device
        )));
    }
    let expected = format!("{}:{}@{}", c.device, row.name, row.version);
    if format!("{}:{}@{}", c.device, c.name, c.version) != expected {
        return Err(FleetError::Request(format!(
            "--confirm does not match: assigning bundle {} to {} needs {}",
            row.id,
            c.device,
            shown(&expected)
        )));
    }
    Ok(())
}

/// Step 3: the device exists and has no open action.
fn check_device(client: &Client, device: &str) -> Result<(), FleetError> {
    let Some(view) = get_target(client, device)? else {
        return Err(FleetError::Request(format!(
            "no target {device}: enrol it with `fleet targets create {device}`"
        )));
    };
    let status = Fields::of(&view, "the target view")
        .and_then(|f| f.str("updateStatus").map(str::to_string))
        .map_err(|_| {
            FleetError::Request(format!(
                "{} sent a target view without an updateStatus",
                client.base_url()
            ))
        })?;
    if status == STATUS_PENDING {
        return Err(FleetError::Request(format!(
            "target {device} has an open action: a new assignment would supersede it; wait until \
             it finishes (`fleet devices`)"
        )));
    }
    Ok(())
}

/// Step 4: the chip the device reported must be the chip of the bundle.
fn check_chip(client: &Client, device: &str, bundle_chip: &str) -> Result<(), FleetError> {
    let path = format!("{}/attributes", device_path(device));
    let reported = match client.get(&path)? {
        (200, body) => {
            let value = parse_json(&body).map_err(|why| {
                FleetError::Request(format!(
                    "{} did not send device attributes ({why})",
                    client.base_url()
                ))
            })?;
            value
                .get("chip")
                .and_then(Value::as_str)
                .map(str::to_string)
        }
        // A device without attributes has not reported anything yet.
        (204 | 404, _) => None,
        (status, _) => {
            client.check_status(&path, status)?;
            None
        }
    };
    match reported {
        None => Err(FleetError::Request(format!(
            "{device} has not reported its chip yet (it does at its first poll of each boot): \
             wait for that poll, see `fleet devices`"
        ))),
        Some(r) if r != bundle_chip => Err(FleetError::Request(format!(
            "{device} reports chip {}, the bundle is for {}",
            shown(&r),
            shown(bundle_chip)
        ))),
        Some(_) => Ok(()),
    }
}

fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Step 5: the id of the set that holds exactly this bundle, if there is one.
fn find_set(client: &Client, row: &BundleRow) -> Result<Option<u64>, FleetError> {
    if !plain_name(&row.name) || !plain_name(&row.version) {
        return Err(FleetError::Request(format!(
            "bundle {} has a name or version with characters outside [A-Za-z0-9._-]: refusing to \
             look its distribution set up",
            row.id
        )));
    }
    let query = encode_path_segment(&format!("name=={};version=={}", row.name, row.version));
    let path = format!("{SETS_PATH}?limit={SETS_LIMIT}&q={query}");
    let body = client.send(&Request::get(&path))?;
    let bad = |why: &str| {
        FleetError::Request(format!(
            "{} did not send a distribution set list ({why})",
            client.base_url()
        ))
    };
    let value = parse_json(&body).map_err(|why| bad(&why))?;
    let f = Fields::of(&value, "the list").map_err(|why| bad(&why))?;
    let content = f.array("content").map_err(|why| bad(&why))?;
    let total = f.u64("total").map_err(|why| bad(&why))?;
    if u64::try_from(content.len()).ok() != Some(total) {
        return Err(FleetError::Request(format!(
            "the distribution set list for bundle {} is not whole; not guessing which set to use",
            row.id
        )));
    }
    let mut matching = Vec::new();
    for (i, set) in content.iter().enumerate() {
        let s = Fields::of(set, format!("set {}", i + 1)).map_err(|why| bad(&why))?;
        if s.str("name") == Ok(row.name.as_str()) && s.str("version") == Ok(row.version.as_str()) {
            let id = s.u64("id").map_err(|why| bad(&why))?;
            let modules: Vec<Option<u64>> = s
                .array("modules")
                .map_err(|why| bad(&why))?
                .iter()
                .map(|m| m.get("id").and_then(Value::as_u64))
                .collect();
            matching.push((id, modules));
        }
    }
    match matching.as_slice() {
        [] => Ok(None),
        [(id, modules)] if modules.as_slice() == [Some(row.id)] => Ok(Some(*id)),
        [(id, _)] => Err(FleetError::Request(format!(
            "distribution set {id} holds other modules than bundle {}: refusing to assign it",
            row.id
        ))),
        _ => Err(FleetError::Request(format!(
            "more than one distribution set is named like bundle {}: not guessing which to use",
            row.id
        ))),
    }
}

fn lost(what: String, reason: &str) -> FleetError {
    FleetError::Lost {
        what,
        reason: reason.to_string(),
        hint: LOST_HINT.to_string(),
        answered: true,
    }
}

/// Step 5b: create the set of this bundle; the answer must be that one set.
fn create_set(client: &Client, row: &BundleRow) -> Result<u64, FleetError> {
    let body = json!([{
        "name": row.name, "version": row.version, "type": SET_TYPE,
        "modules": [{ "id": row.id }]
    }])
    .to_string();
    let answer = client.send(
        &Request::write(Method::Post, SETS_PATH, LOST_HINT)
            .with_body("application/json", body.as_bytes())
            .success(201),
    )?;
    let what = format!("POST {SETS_PATH}");
    let bad = |why: &str| {
        lost(
            what.clone(),
            &format!("the 201 answer is not a usable set: {why}"),
        )
    };
    let value = parse_json(&answer).map_err(|why| bad(&why))?;
    let Value::Array(sets) = &value else {
        return Err(bad("it is not a list"));
    };
    let [set] = sets.as_slice() else {
        return Err(bad("it is not exactly one set"));
    };
    let f = Fields::of(set, "the set").map_err(|why| bad(&why))?;
    if f.str("name") != Ok(row.name.as_str()) || f.str("version") != Ok(row.version.as_str()) {
        return Err(bad("it is another set"));
    }
    f.u64("id").map_err(|why| bad(&why))
}

/// Step 6: the assignment. Returns the answer and the action id (none when already assigned).
fn assign_set(client: &Client, device: &str, set: u64) -> Result<(Value, Option<u64>), FleetError> {
    let path = format!("{}/assignedDS", device_path(device));
    let body = json!([{ "id": set }]).to_string();
    let answer = client.send(
        &Request::write(Method::Post, &path, LOST_HINT)
            .with_body("application/json", body.as_bytes())
            .success(200),
    )?;
    let what = format!("POST {path}");
    let bad = |why: &str| {
        lost(
            what.clone(),
            &format!("the answer is not one assignment: {why}"),
        )
    };
    let value = parse_json(&answer).map_err(|why| bad(&why))?;
    let f = Fields::of(&value, "the answer").map_err(|why| bad(&why))?;
    let assigned = f.u64("assigned").map_err(|why| bad(&why))?;
    let already = f.u64("alreadyAssigned").map_err(|why| bad(&why))?;
    let action = match (assigned, already) {
        (1, 0) => {
            let actions = f.array("assignedActions").map_err(|why| bad(&why))?;
            let [one] = actions else {
                return Err(bad("not exactly one action"));
            };
            let id = one
                .get("id")
                .and_then(Value::as_u64)
                .ok_or_else(|| bad("the action has no id"))?;
            Some(id)
        }
        (0, 1) => None,
        _ => return Err(bad("the counts are not one assignment")),
    };
    Ok((value, action))
}

/// Step 7: the device must report the set as assigned.
fn read_back(
    client: &Client,
    device: &str,
    set: u64,
    action: Option<u64>,
) -> Result<(), FleetError> {
    let path = format!("{}/assignedDS", device_path(device));
    let seen = match client.get(&path)? {
        (200, body) => parse_json(&body)
            .ok()
            .and_then(|v| v.get("id").and_then(Value::as_u64)),
        (204, _) => None,
        (status, _) => {
            client.check_status(&path, status)?;
            None
        }
    };
    if seen == Some(set) {
        return Ok(());
    }
    let accepted = action.map_or_else(String::new, |a| format!(" (action {a})"));
    Err(FleetError::Request(format!(
        "the server accepted the assignment{accepted} but {device} does not report set {set} as \
         assigned: check `fleet devices`"
    )))
}

fn page(
    client: &Client,
    deleted: bool,
    after: Option<u64>,
) -> Result<super::BundleView, FleetError> {
    let path = list_path(deleted, after);
    let body = client.send(&Request::get(&path).max_body(BODY_MAX))?;
    let value = parse_json(&body).map_err(|why| super::not_a_view(client.base_url(), &why))?;
    parse_view(&value).map_err(|why| super::not_a_view(client.base_url(), &why))
}

/// The seven steps. The text of a success goes to `out`.
fn run(
    client: &Client,
    c: &Confirm,
    bundle_id: Option<u64>,
    json_out: bool,
    out: &mut dyn std::io::Write,
) -> Result<(), FleetError> {
    let row = match bundle_id {
        Some(id) => find_bundle(id, |after| page(client, true, after))?,
        None => find_live(c, |after| page(client, false, after))?,
    };
    check_bundle(&row, c)?;
    check_device(client, &c.device)?;
    let chip = row.chip.as_deref().unwrap_or_default();
    check_chip(client, &c.device, chip)?;
    let set = match find_set(client, &row)? {
        Some(id) => id,
        None => create_set(client, &row)?,
    };
    // From here on, writes.
    let (answer, action) = assign_set(client, &c.device, set)?;
    read_back(client, &c.device, set, action)?;
    let label = shown(&format!("{}@{}", row.name, row.version));
    let text = if json_out {
        let pretty = serde_json::to_string_pretty(&answer)
            .map_err(|_| FleetError::Request("the answer cannot be written as JSON".into()))?;
        format!("{}\n", terminal_safe_json(&pretty))
    } else if let Some(a) = action {
        format!(
            "assigned bundle {} ({label}) to {}: set {set}, action {a}\n",
            row.id, c.device
        )
    } else {
        format!(
            "bundle {} ({label}) is already assigned to {} as set {set}: nothing new\n",
            row.id, c.device
        )
    };
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| {
            FleetError::Request(format!(
                "the assignment was made, but the result could not be written to stdout ({})",
                e.kind()
            ))
        })
}

/// `fleet assign`: usage checks, then connect, then the seven steps.
pub fn assign(args: AssignArgs) -> anyhow::Result<ExitCode> {
    let confirm = match parse_args(&args) {
        Ok(c) => c,
        // A usage error (exit 2) that does not echo the value.
        Err(message) => Cli::command()
            .error(clap::error::ErrorKind::ValueValidation, message)
            .exit(),
    };
    let client = Access::resolve(args.mgmt_url.as_deref())?.connect()?;
    run(
        &client,
        &confirm,
        args.bundle_id,
        args.json,
        &mut std::io::stdout().lock(),
    )?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::test_client;
    use crate::fleet::tls_fake::{Options, Recorded, Reply, TlsFake};

    fn serve(handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> TlsFake {
        TlsFake::with(
            Options {
                shared_root: true,
                ..Options::default()
            },
            handler,
        )
    }

    fn json_reply(status: u16, body: &Value) -> Reply {
        Reply::Answer {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.to_string(),
        }
    }

    fn row(id: u64, chip: Option<&str>, bound: Option<&str>, deleted: bool) -> Value {
        json!({
            "id": id, "name": "clock-1.2", "version": "1.2.0", "chip": chip, "artifacts": 1,
            "sizeBytes": null, "sha256": null, "createdAt": 1_795_342_500_000u64,
            "boundTarget": bound, "deletedAt": if deleted { json!(1u64) } else { Value::Null },
            "assignedTo": 0, "installedOn": 0, "openActions": 0, "rollouts": 0,
            "downgrade": false, "deletable": true, "blockedBy": []
        })
    }

    fn view(rows: Vec<Value>, next: Option<u64>) -> Value {
        json!({
            "now": 1_795_342_530_000u64, "usedBytes": 1, "maxBytes": 100, "count": 1,
            "maxCount": 64, "total": 1, "nextAfter": next, "bundles": rows
        })
    }

    /// What the fake backend holds and how its write answers go.
    #[derive(Clone)]
    struct World {
        rows: Vec<Value>,
        update_status: &'static str,
        attributes: Value,
        /// Distribution sets the lookup returns.
        sets: Vec<Value>,
        assign_answer: Value,
        assigned_now: Value,
    }

    fn world() -> World {
        World {
            rows: vec![row(7, Some("esp32c6"), None, false)],
            update_status: "in_sync",
            attributes: json!({"chip": "esp32c6"}),
            sets: vec![],
            assign_answer: json!({"assigned": 1, "alreadyAssigned": 0, "assignedActions": [{"id": 55}]}),
            assigned_now: json!({"id": 31, "name": "clock-1.2", "version": "1.2.0"}),
        }
    }

    fn set(id: u64, modules: &[u64]) -> Value {
        let mods: Vec<Value> = modules.iter().map(|m| json!({"id": m})).collect();
        json!({"id": id, "name": "clock-1.2", "version": "1.2.0", "modules": mods})
    }

    /// The answers of a healthy backend; a test overrides one route and falls back to this.
    fn answer(w: &World, rec: &Recorded) -> Reply {
        let (path, query) = rec
            .target
            .split_once('?')
            .unwrap_or((rec.target.as_str(), ""));
        match (rec.method.as_str(), path) {
            ("GET", "/rest/v1/fleet/bundles") => {
                let rows = if query.contains("deleted=true") {
                    w.rows.clone()
                } else {
                    w.rows
                        .iter()
                        .filter(|r| r["deletedAt"].is_null())
                        .cloned()
                        .collect()
                };
                json_reply(200, &view(rows, None))
            }
            ("GET", "/rest/v1/targets/dev-a1") => json_reply(
                200,
                &json!({"controllerId": "dev-a1", "updateStatus": w.update_status}),
            ),
            ("GET", "/rest/v1/targets/dev-a1/attributes") => json_reply(200, &w.attributes),
            ("GET", "/rest/v1/distributionsets") => json_reply(
                200,
                &json!({"content": w.sets, "total": w.sets.len(), "size": w.sets.len()}),
            ),
            ("POST", "/rest/v1/distributionsets") => json_reply(
                201,
                &json!([{"id": 31, "name": "clock-1.2", "version": "1.2.0"}]),
            ),
            ("POST", "/rest/v1/targets/dev-a1/assignedDS") => json_reply(200, &w.assign_answer),
            ("GET", "/rest/v1/targets/dev-a1/assignedDS") => json_reply(200, &w.assigned_now),
            _ => Reply::status(404, ""),
        }
    }

    fn backend(w: World) -> TlsFake {
        serve(move |rec| answer(&w, rec))
    }

    fn confirm(s: &str) -> Confirm {
        parse_confirm(s).expect("valid confirm")
    }

    fn go(fake: &TlsFake, id: Option<u64>, conf: &str) -> (Result<(), FleetError>, String) {
        let client = test_client(fake).expect("client");
        let mut out = Vec::new();
        let r = run(&client, &confirm(conf), id, false, &mut out);
        (r, String::from_utf8_lossy(&out).into_owned())
    }

    const CONF: &str = "dev-a1:clock-1.2@1.2.0";

    fn trace(fake: &TlsFake) -> Vec<(String, String)> {
        fake.requests()
            .into_iter()
            .map(|r| {
                let path = r.target.split('?').next().unwrap_or_default().to_string();
                (r.method, path)
            })
            .collect()
    }

    fn writes(fake: &TlsFake) -> usize {
        fake.requests().iter().filter(|r| r.method != "GET").count()
    }

    #[test]
    fn the_seven_steps_run_in_order_and_the_assignment_body_is_the_set_id_only() {
        let fake = backend(world());
        let (r, out) = go(&fake, Some(7), CONF);
        r.expect("assigned");
        assert_eq!(
            out,
            "assigned bundle 7 (clock-1.2@1.2.0) to dev-a1: set 31, action 55\n"
        );
        let t = trace(&fake);
        let t: Vec<(&str, &str)> = t.iter().map(|(m, p)| (m.as_str(), p.as_str())).collect();
        assert_eq!(
            t,
            vec![
                ("GET", "/rest/v1/fleet/bundles"),
                ("GET", "/rest/v1/targets/dev-a1"),
                ("GET", "/rest/v1/targets/dev-a1/attributes"),
                ("GET", "/rest/v1/distributionsets"),
                ("POST", "/rest/v1/distributionsets"),
                ("POST", "/rest/v1/targets/dev-a1/assignedDS"),
                ("GET", "/rest/v1/targets/dev-a1/assignedDS"),
            ]
        );
        let seen = fake.requests();
        assert!(seen[1].target.starts_with("/rest/v1/targets/dev-a1"));
        assert!(seen[0].target.contains("deleted=true"));
        assert!(
            seen[3]
                .target
                .ends_with("limit=500&q=name%3D%3Dclock-1.2%3Bversion%3D%3D1.2.0"),
            "{}",
            seen[3].target
        );
        let create: Value = serde_json::from_slice(&seen[4].body).expect("json");
        assert_eq!(
            create,
            json!([{"name": "clock-1.2", "version": "1.2.0", "type": "os", "modules": [{"id": 7}]}])
        );
        assert_eq!(String::from_utf8_lossy(&seen[5].body), r#"[{"id":31}]"#);
    }

    #[test]
    fn an_existing_set_with_exactly_the_bundle_is_reused_without_a_set_create() {
        let mut w = world();
        w.sets = vec![set(31, &[7])];
        let fake = backend(w);
        go(&fake, Some(7), CONF).0.expect("assigned");
        assert_eq!(writes(&fake), 1);
        assert!(!trace(&fake).contains(&("POST".into(), "/rest/v1/distributionsets".into())));
    }

    #[test]
    fn the_exact_filter_ignores_sets_the_servers_loose_match_returned() {
        let mut w = world();
        let mut other = set(99, &[3]);
        other["name"] = json!("clock-1.2x");
        w.sets = vec![other];
        let fake = backend(w);
        go(&fake, Some(7), CONF).0.expect("assigned");
        assert!(trace(&fake).contains(&("POST".into(), "/rest/v1/distributionsets".into())));
    }

    #[test]
    fn a_generic_bundle_and_one_bound_to_this_device_are_both_assigned() {
        for bound in [None, Some("dev-a1")] {
            let mut w = world();
            w.rows = vec![row(7, Some("esp32c6"), bound, false)];
            let fake = backend(w);
            go(&fake, Some(7), CONF).0.expect("assigned");
        }
    }

    #[test]
    fn every_refusal_comes_before_the_first_write() {
        type Tweak = fn(&mut World);
        let cases: Vec<(&str, Tweak, Option<u64>, &str, &str)> = vec![
            (
                "deleted",
                |w| w.rows = vec![row(7, Some("esp32c6"), None, true)],
                Some(7),
                CONF,
                "is deleted",
            ),
            (
                "no chip",
                |w| w.rows = vec![row(7, None, None, false)],
                Some(7),
                CONF,
                "has no chip",
            ),
            (
                "bound elsewhere",
                |w| w.rows = vec![row(7, Some("esp32c6"), Some("dev-b2"), false)],
                Some(7),
                CONF,
                "bound to another device (dev-b2)",
            ),
            (
                "bad confirm",
                |_| {},
                Some(7),
                "dev-a1:clock-1.2@1.2.1",
                "--confirm does not match",
            ),
            (
                "case",
                |_| {},
                Some(7),
                "dev-a1:Clock-1.2@1.2.0",
                "--confirm does not match",
            ),
            (
                "trailing space",
                |_| {},
                Some(7),
                "dev-a1:clock-1.2@1.2.0 ",
                "--confirm does not match",
            ),
            (
                "unknown bundle",
                |_| {},
                Some(8),
                CONF,
                "no bundle with id 8",
            ),
            (
                "open action",
                |w| w.update_status = "pending",
                Some(7),
                CONF,
                "has an open action",
            ),
            (
                "no chip reported",
                |w| w.attributes = json!({}),
                Some(7),
                CONF,
                "has not reported its chip",
            ),
            (
                "other chip",
                |w| w.attributes = json!({"chip": "esp32s3"}),
                Some(7),
                CONF,
                "reports chip esp32s3, the bundle is for esp32c6",
            ),
            (
                "other modules",
                |w| w.sets = vec![set(31, &[7, 8])],
                Some(7),
                CONF,
                "holds other modules",
            ),
            (
                "two sets",
                |w| w.sets = vec![set(31, &[7]), set(32, &[7])],
                Some(7),
                CONF,
                "more than one distribution set",
            ),
            (
                "none live",
                |w| w.rows = vec![],
                None,
                CONF,
                "no live bundle",
            ),
            (
                "several live",
                |w| {
                    w.rows = vec![
                        row(7, Some("esp32c6"), None, false),
                        row(8, Some("esp32c6"), None, false),
                    ]
                },
                None,
                CONF,
                "2 live bundles are clock-1.2@1.2.0 (ids 7, 8): give the bundle id",
            ),
        ];
        for (name, tweak, id, conf, want) in cases {
            let mut w = world();
            tweak(&mut w);
            let fake = backend(w);
            let (r, out) = go(&fake, id, conf);
            let e = r.expect_err(name);
            assert!(e.to_string().contains(want), "{name}: {e}");
            assert_eq!(e.exit_code(), 1, "{name}");
            assert_eq!(writes(&fake), 0, "{name}: no write before a refusal");
            assert_eq!(out, "", "{name}");
        }
    }

    #[test]
    fn a_missing_target_and_an_unlisted_status_are_refused_before_any_write() {
        let fake = serve(|rec| {
            if rec.target.starts_with("/rest/v1/fleet/bundles") {
                json_reply(200, &view(vec![row(7, Some("esp32c6"), None, false)], None))
            } else {
                Reply::status(404, "")
            }
        });
        let e = go(&fake, Some(7), CONF).0.expect_err("404");
        assert!(e.to_string().contains("no target dev-a1"), "{e}");
        assert_eq!(writes(&fake), 0);
    }

    #[test]
    fn a_hostile_set_list_that_is_not_whole_is_not_guessed_from() {
        let fake = serve(
            |rec| match rec.target.split('?').next().unwrap_or_default() {
                "/rest/v1/fleet/bundles" => {
                    json_reply(200, &view(vec![row(7, Some("esp32c6"), None, false)], None))
                }
                "/rest/v1/targets/dev-a1" => json_reply(200, &json!({"updateStatus": "in_sync"})),
                "/rest/v1/targets/dev-a1/attributes" => {
                    json_reply(200, &json!({"chip": "esp32c6"}))
                }
                "/rest/v1/distributionsets" => json_reply(200, &json!({"content": [], "total": 3})),
                _ => Reply::status(404, ""),
            },
        );
        let e = go(&fake, Some(7), CONF).0.expect_err("not whole");
        assert!(e.to_string().contains("not whole"), "{e}");
        assert_eq!(writes(&fake), 0);
    }

    #[test]
    fn a_confirmation_mismatch_shows_the_expected_text_escaped() {
        let mut w = world();
        let mut r = row(7, Some("esp32c6"), None, false);
        r["name"] = json!("n\u{1b}[2J");
        w.rows = vec![r];
        let fake = backend(w);
        let e = go(&fake, Some(7), "dev-a1:x@1").0.expect_err("mismatch");
        let text = e.to_string();
        assert!(text.contains("n\\u{1b}[2J"), "{text}");
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn already_assigned_is_a_success_with_nothing_new() {
        let mut w = world();
        w.sets = vec![set(31, &[7])];
        w.assign_answer = json!({"assigned": 0, "alreadyAssigned": 1});
        let fake = backend(w);
        let (r, out) = go(&fake, Some(7), CONF);
        r.expect("nothing new");
        assert_eq!(
            out,
            "bundle 7 (clock-1.2@1.2.0) is already assigned to dev-a1 as set 31: nothing new\n"
        );
    }

    #[test]
    fn a_read_back_of_another_set_or_none_is_not_reported_as_assigned() {
        for back in [json!({"id": 99}), json!({"no": "id"})] {
            let mut w = world();
            w.assigned_now = back;
            let fake = backend(w);
            let e = go(&fake, Some(7), CONF).0.expect_err("read-back");
            let text = e.to_string();
            assert!(
                text.contains(
                    "accepted the assignment (action 55) but dev-a1 does not report set 31"
                ),
                "{text}"
            );
            assert_eq!(writes(&fake), 2, "never retried");
        }
        // 204: no assigned set at all.
        let w = world();
        let fake = serve(move |rec| {
            if rec.method == "GET" && rec.target == "/rest/v1/targets/dev-a1/assignedDS" {
                Reply::status(204, "")
            } else {
                answer(&w, rec)
            }
        });
        let e = go(&fake, Some(7), CONF).0.expect_err("204");
        assert!(e.to_string().contains("does not report set 31"), "{e}");
    }

    #[test]
    fn an_assignment_answer_that_is_not_one_assignment_is_refused() {
        for bad in [
            json!({"assigned": 2, "alreadyAssigned": 0, "assignedActions": [{"id": 1}]}),
            json!({"assigned": 1, "alreadyAssigned": 1}),
            json!({"assigned": 1, "alreadyAssigned": 0, "assignedActions": []}),
            json!({"assigned": 1, "alreadyAssigned": 0, "assignedActions": [{}]}),
            json!([]),
        ] {
            let mut w = world();
            w.assign_answer = bad.clone();
            let fake = backend(w);
            let e = go(&fake, Some(7), CONF).0.expect_err("bad answer");
            assert!(matches!(e, FleetError::Lost { .. }), "{bad}: {e:?}");
            assert!(e.to_string().contains("`fleet devices`"), "{e}");
        }
    }

    #[test]
    fn a_server_refusal_of_the_assignment_shows_only_the_escaped_message() {
        let w = world();
        let fake = serve(move |rec| {
            if rec.method == "POST" && rec.target.ends_with("/assignedDS") {
                json_reply(409, &json!({"message": "busy\u{1b}[2J"}))
            } else {
                answer(&w, rec)
            }
        });
        let e = go(&fake, Some(7), CONF).0.expect_err("409");
        assert_eq!(e.to_string(), "HTTP 409: busy\\u{1b}[2J");
        assert_eq!(e.exit_code(), 1);
    }

    #[test]
    fn a_lost_assignment_answer_points_to_devices_and_is_not_retried() {
        let w = world();
        let fake = serve(move |rec| {
            if rec.method == "POST" && rec.target.ends_with("/assignedDS") {
                Reply::Drop
            } else {
                answer(&w, rec)
            }
        });
        let e = go(&fake, Some(7), CONF).0.expect_err("lost");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert!(e.to_string().contains("check `fleet devices`"), "{e}");
        assert_eq!(
            fake.requests()
                .iter()
                .filter(|r| r.target.ends_with("/assignedDS") && r.method == "POST")
                .count(),
            1
        );
    }

    #[test]
    fn a_created_set_answer_that_is_not_the_set_is_a_lost_write_and_stops_before_the_assignment() {
        let w = world();
        let fake = serve(move |rec| {
            if rec.method == "POST" && rec.target == "/rest/v1/distributionsets" {
                json_reply(201, &json!([{"id": 31, "name": "other", "version": "1"}]))
            } else {
                answer(&w, rec)
            }
        });
        let e = go(&fake, Some(7), CONF).0.expect_err("wrong set");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert_eq!(writes(&fake), 1);
    }

    #[test]
    fn json_prints_the_servers_assignment_answer() {
        let fake = backend(world());
        let client = test_client(&fake).expect("client");
        let mut out = Vec::new();
        run(&client, &confirm(CONF), Some(7), true, &mut out).expect("assigned");
        let printed: Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(printed, world().assign_answer);
    }

    #[test]
    fn the_set_lookup_refuses_names_outside_the_plain_set() {
        let mut w = world();
        let mut r = row(7, Some("esp32c6"), None, false);
        r["name"] = json!("a b;c");
        w.rows = vec![r];
        let fake = backend(w);
        let e = go(&fake, Some(7), "dev-a1:a b;c@1.2.0")
            .0
            .expect_err("odd name");
        assert!(e.to_string().contains("outside [A-Za-z0-9._-]"), "{e}");
        assert_eq!(writes(&fake), 0);
        assert!(
            !trace(&fake)
                .iter()
                .any(|(_, p)| p == "/rest/v1/distributionsets"),
            "no lookup was made"
        );
    }

    #[test]
    fn without_an_id_the_one_live_bundle_is_assigned_and_a_deleted_twin_is_ignored() {
        let mut w = world();
        w.rows = vec![
            row(9, Some("esp32c6"), None, true),
            row(7, Some("esp32c6"), None, false),
        ];
        let fake = backend(w);
        let (r, out) = go(&fake, None, CONF);
        r.expect("assigned");
        assert!(out.starts_with("assigned bundle 7 "), "{out}");
        assert!(!fake.requests()[0].target.contains("deleted=true"));
    }

    fn row_named(id: u64) -> BundleRow {
        let v = view(vec![row(id, Some("c"), None, false)], None);
        parse_view(&v).expect("view").bundles.remove(0)
    }

    fn pages_view(id: u64, next: Option<u64>) -> Result<super::super::BundleView, FleetError> {
        let mut v = parse_view(&view(vec![], next)).expect("view");
        v.bundles.push(row_named(id));
        Ok(v)
    }

    #[test]
    fn without_an_id_the_lookup_follows_next_after_to_a_later_page() {
        let mut asked = Vec::new();
        let found = find_live(&confirm(CONF), |after| {
            asked.push(after);
            match after {
                None => pages_view(1000, Some(500)).map(|mut v| {
                    v.bundles[0].name = "other".into();
                    v
                }),
                _ => pages_view(7, None),
            }
        })
        .expect("found");
        assert_eq!(found.id, 7);
        assert_eq!(asked, vec![None, Some(500)]);
    }

    #[test]
    fn without_an_id_a_listing_longer_than_the_page_cap_refuses() {
        let mut n = 0u64;
        let e = find_live(&confirm(CONF), |_| {
            n += 1;
            pages_view(n, Some(10_000 - n)).map(|mut v| {
                v.bundles[0].name = "other".into();
                v
            })
        })
        .expect_err("cap");
        assert!(
            e.to_string()
                .contains("more than 20 pages: give the bundle id"),
            "{e}"
        );
    }

    #[test]
    fn the_confirmation_splits_at_the_first_colon_and_the_last_at() {
        assert_eq!(
            parse_confirm("dev-a1:a@b@1.0"),
            Some(Confirm {
                device: "dev-a1".into(),
                name: "a@b".into(),
                version: "1.0".into()
            })
        );
        assert_eq!(
            parse_confirm("dev-a1:x:y@1").map(|c| c.name),
            Some("x:y".into())
        );
        for bad in [
            "",
            "dev-a1",
            "dev-a1:x",
            "dev-a1:@1",
            "dev-a1:x@",
            ":x@1",
            "Dev:x@1",
            "svc-a1:x@1",
            "ab:x@1",
        ] {
            assert_eq!(parse_confirm(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn usage_checks_name_the_option_and_never_the_value() {
        let args = |target: Option<&str>, confirm: &str| AssignArgs {
            bundle_id: None,
            target: target.map(str::to_string),
            confirm: confirm.to_string(),
            json: false,
            mgmt_url: None,
        };
        assert!(parse_args(&args(None, CONF)).is_ok());
        assert!(parse_args(&args(Some("dev-a1"), CONF)).is_ok());
        assert_eq!(
            parse_args(&args(None, "junk")).err(),
            Some("--confirm is not valid")
        );
        assert_eq!(
            parse_args(&args(Some("Bad"), CONF)).err(),
            Some("--target is not a valid controller id")
        );
        assert_eq!(
            parse_args(&args(Some("dev-b2"), CONF)).err(),
            Some("--target names another device than --confirm")
        );
    }
}
