//! `fleet rollouts create`: a staged rollout of one bundle over ordered device groups, created
//! and left `ready`, never started.
//!
//! Every read comes first, every refusal before the first write (ADR-008):
//! 1. usage checks (exit 2, including the backend's filter length limit and a PAUSE after the
//!    last group) and `--confirm` (exit 1), before any connection;
//! 2. the live bundle of `--bundle` (`GET /rest/v1/fleet/bundles`, the one backend-only route,
//!    shared with `fleet assign`), with a chip, generic or bound to the only device;
//! 3. per device, in group order: `GET /targets/{id}` (it exists, no open action) and its
//!    reported chip, the bundle's chip;
//! 4. `GET /rollouts`: the name is not taken (a 409 after the set create would leave a set);
//! 5. `GET /distributionsets?q=...`: the set of this bundle, if there is one;
//! 6. the halt rule of each group on stderr, then `POST /distributionsets` only if there was no set;
//! 7. `POST /rollouts`, once, never retried.
//!
//! The set create is the only write before the rollout `POST`. A later 400 or 409 can leave that
//! set behind: it is harmless and reused by the next create or `fleet assign` of the bundle.

use std::collections::HashSet;
use std::process::ExitCode;

use clap::CommandFactory as _;
use serde_json::{Value, json};

use super::{MAX_PAGES, NAME_MAX, parse_rollout, print, status_hook};
use crate::actions::parse_content_page;
use crate::bundles::BundleRow;
use crate::bundles::assign::refuse_open_action;
use crate::bundles::resolve::{
    BundleRef, check_chip, create_set, find_set, live_bundle, plain_name, shown,
};
use crate::cli::{Cli, GroupSpec, SuccessAction};
use crate::fleet::view::parse_json;
use crate::fleet::{Access, Client, FleetError, Method, Request, valid_controller_id};
use crate::targets::get_target;

const ROLLOUTS_PATH: &str = "/rest/v1/rollouts";
/// The backend accepts at most this many groups in one rollout.
const MAX_GROUPS: usize = 500;
/// Two reads per device happen before the first write, and the rollout filter lists them all.
const MAX_DEVICES: usize = 500;
/// The fleet backend refuses an RSQL filter longer than this many bytes with a 400 (its RSQL
/// length limit). Checked on the rollout filter and on each group's filter, before any write.
const MAX_FILTER_BYTES: usize = 1024;
/// A lost answer to the rollout `POST`: the rollout may exist, the list tells.
const LOST_HINT: &str = "the rollout may exist: check `fleet rollouts list` before retrying";
/// A lost answer to the set create: the set is found and reused by the next try.
const SET_LOST_HINT: &str =
    "the distribution set may exist: run the command again, it reuses an existing set";

pub struct CreateArgs {
    pub name: String,
    pub bundle: String,
    pub groups: Vec<GroupSpec>,
    pub success_threshold: u8,
    pub error_threshold: u8,
    pub success_action: SuccessAction,
    /// The first group's action; `None` means `success_action`.
    pub canary_success_action: Option<SuccessAction>,
    pub confirm: String,
    pub mgmt_url: Option<String>,
}

/// The arguments after the usage checks.
#[derive(Debug)]
struct Plan {
    name: String,
    bundle: BundleRef,
    groups: Vec<GroupSpec>,
    success: u8,
    error: u8,
    /// What follows the first group (the canary).
    canary_action: SuccessAction,
    /// What follows every other group, and the rollout-level fallback (`--success-action`).
    wave_action: SuccessAction,
}

impl Plan {
    /// What follows the group at `index`: the canary's own action, else the waves'.
    fn action_of(&self, index: usize) -> SuccessAction {
        if index == 0 {
            self.canary_action
        } else {
            self.wave_action
        }
    }

    fn devices(&self) -> impl Iterator<Item = &str> {
        self.groups
            .iter()
            .flat_map(|g| g.devices.iter().map(String::as_str))
    }

    fn expected_confirm(&self) -> String {
        format!("{}:{}@{}", self.name, self.bundle.name, self.bundle.version)
    }
}

/// The usage checks across arguments, before any connection: texts name the option, never its
/// value (exit 2).
fn parse_args(args: &CreateArgs) -> Result<Plan, String> {
    if !plain_name(&args.name) || args.name.len() > NAME_MAX {
        return Err(format!("--name needs 1 to {NAME_MAX} of A-Z a-z 0-9 . _ -"));
    }
    let bundle = args
        .bundle
        .rsplit_once('@')
        .filter(|(n, v)| plain_name(n) && plain_name(v))
        .map(|(name, version)| BundleRef {
            name: name.to_string(),
            version: version.to_string(),
        })
        .ok_or("--bundle is <name>@<version>, both of A-Z a-z 0-9 . _ -")?;
    if args.groups.len() > MAX_GROUPS {
        return Err(format!("--group is given more than {MAX_GROUPS} times"));
    }
    let mut names = HashSet::new();
    let mut devices = HashSet::new();
    for g in &args.groups {
        if !names.insert(g.name.as_str()) {
            return Err("--group names the same group twice".to_string());
        }
        if g.devices.is_empty() || !g.devices.iter().all(|d| valid_controller_id(d)) {
            return Err("--group needs devices that are valid controller ids".to_string());
        }
        for d in &g.devices {
            if !devices.insert(d.as_str()) {
                return Err("--group lists a device twice (in one group or in two)".to_string());
            }
        }
    }
    if devices.len() > MAX_DEVICES {
        return Err(format!(
            "--group lists more than {MAX_DEVICES} devices in all"
        ));
    }
    // Each group's filter first, then the rollout's, which lists every device.
    for g in &args.groups {
        check_filter_len(
            "--group lists so many devices in one group that its filter",
            &filter(g.devices.iter().map(String::as_str)),
        )?;
    }
    check_filter_len(
        "--group lists so many devices that the rollout filter",
        &filter(
            args.groups
                .iter()
                .flat_map(|g| g.devices.iter().map(String::as_str)),
        ),
    )?;
    let plan = Plan {
        name: args.name.clone(),
        bundle,
        groups: args.groups.clone(),
        success: args.success_threshold,
        error: args.error_threshold,
        canary_action: args.canary_success_action.unwrap_or(args.success_action),
        wave_action: args.success_action,
    };
    // `resume` has no group to start after the last one, so the rollout would never finish.
    // The group name was validated by `group_arg`, so echoing it is safe.
    if let Some(last) = plan.groups.len().checked_sub(1)
        && plan.action_of(last) == SuccessAction::Pause
    {
        return Err(format!(
            "the last group {} cannot end in a pause: `fleet rollouts resume` has no group to \
             start after it; use nextgroup there (--success-action, or --canary-success-action \
             for a one-group rollout)",
            plan.groups[last].name
        ));
    }
    Ok(plan)
}

/// Refuses a filter the server would answer with a 400; names the option, never a value.
fn check_filter_len(what: &str, filter: &str) -> Result<(), String> {
    match filter.len().checked_sub(MAX_FILTER_BYTES) {
        Some(over) if over > 0 => Err(format!(
            "{what} would be {over} {} over the fleet backend's {MAX_FILTER_BYTES}-byte limit; \
             the rollout needs fewer devices",
            if over == 1 { "byte" } else { "bytes" }
        )),
        _ => Ok(()),
    }
}

/// `--confirm` is compared whole, never split: exit 1, before any connection.
fn check_confirm(plan: &Plan, confirm: &str) -> Result<(), FleetError> {
    let expected = plan.expected_confirm();
    if confirm == expected {
        return Ok(());
    }
    Err(FleetError::Request(format!(
        "--confirm does not match: creating rollout {} from bundle {}@{} needs {expected}",
        plan.name, plan.bundle.name, plan.bundle.version
    )))
}

/// The checks on the bundle row; returns the chip every device must report.
fn check_row(row: &BundleRow, plan: &Plan) -> Result<String, FleetError> {
    let Some(chip) = row.chip.clone() else {
        return Err(FleetError::Request(format!(
            "bundle {} has no chip: refusing to roll it out",
            row.id
        )));
    };
    if let Some(bound) = row.bound_target.as_deref() {
        let mut devices = plan.devices();
        match (devices.next(), devices.next()) {
            (Some(only), None) if only == bound => {}
            (Some(only), None) => {
                return Err(FleetError::Request(format!(
                    "bundle {} is bound to another device ({}), not {only}",
                    row.id,
                    shown(bound)
                )));
            }
            _ => {
                return Err(FleetError::Request(format!(
                    "bundle {} is bound to device {}: a rollout of several devices cannot use it",
                    row.id,
                    shown(bound)
                )));
            }
        }
    }
    Ok(chip)
}

/// Every device exists, has no open action and reported the chip of the bundle.
fn check_devices(client: &Client, plan: &Plan, chip: &str) -> Result<(), FleetError> {
    for g in &plan.groups {
        for d in &g.devices {
            let Some(view) = get_target(client, d)? else {
                return Err(FleetError::Request(format!(
                    "no target {d} (group {}): enrol it with `fleet targets create {d}`",
                    g.name
                )));
            };
            // The server cancels an open action as superseded when the group starts, hours on.
            refuse_open_action(client, d, &view)?;
            check_chip(client, d, chip)?;
        }
    }
    Ok(())
}

/// A taken name would be a 409 after the set create: refuse it while nothing is written.
fn check_name_free(client: &Client, name: &str) -> Result<(), FleetError> {
    let (rows, _date) = client.paged_with(
        ROLLOUTS_PATH,
        ("rollout", "rollouts"),
        MAX_PAGES,
        status_hook,
        |body| Ok(parse_content_page(body)?.0),
    )?;
    if rows
        .iter()
        .any(|r| r.get("name").and_then(Value::as_str) == Some(name))
    {
        return Err(FleetError::Request(format!(
            "a rollout named {name} already exists: pick another name (see `fleet rollouts list`)"
        )));
    }
    Ok(())
}

// ---- the halt rule and the payload ------------------------------------------------------------

fn action_name(a: SuccessAction) -> &'static str {
    match a {
        SuccessAction::Nextgroup => "NEXTGROUP",
        SuccessAction::Pause => "PAUSE",
    }
}

/// The halt rule of each group in numbers, one line per group, for stderr. A group halts when
/// `errors * 100 > T * n`, that is at `T * n / 100 + 1` failed devices; it goes on when
/// `finished * 100 >= S * n`, that is at `ceil(S * n / 100)` finished devices.
fn halt_lines(plan: &Plan) -> String {
    let (s, t) = (usize::from(plan.success), usize::from(plan.error));
    let mut out = String::new();
    for (i, g) in plan.groups.iter().enumerate() {
        let then = match plan.action_of(i) {
            SuccessAction::Nextgroup => "nextgroup",
            SuccessAction::Pause => "pause",
        };
        let n = g.devices.len();
        let noun = if n == 1 { "device" } else { "devices" };
        let halts = if t >= 100 {
            "never halts on failures".to_string()
        } else {
            format!(
                "halts when more than {t}% fail, i.e. at {} failed device(s)",
                t * n / 100 + 1
            )
        };
        let goes_on = if s == 0 {
            "goes on without waiting for any success".to_string()
        } else {
            format!(
                "goes on when at least {s}% finish, i.e. {} device(s)",
                (s * n).div_ceil(100)
            )
        };
        out.push_str(&format!(
            "group {} ({n} {noun}): {halts}; {goes_on}; then {then}\n",
            g.name
        ));
    }
    out
}

fn condition(percent: u8) -> Value {
    json!({ "condition": "THRESHOLD", "expression": percent.to_string() })
}

/// `controllerId==a,controllerId==b`: the RSQL OR of these devices. Controller ids are
/// `[a-z0-9-]`, so nothing in them can change the query.
fn filter<'a>(devices: impl Iterator<Item = &'a str>) -> String {
    devices
        .map(|d| format!("controllerId=={d}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// The body of the rollout `POST`: the thresholds at both levels (the rollout-level success
/// action is the waves' one, each group carries its own), the groups in command-line
/// order (the first is the canary) and no `amountGroups`, `dynamic` or `description`.
fn payload(plan: &Plan, set: u64) -> String {
    let success_action = |a: SuccessAction| json!({ "action": action_name(a) });
    let error_action = json!({ "action": "PAUSE" });
    let groups: Vec<Value> = plan
        .groups
        .iter()
        .enumerate()
        .map(|(i, g)| {
            json!({
                "name": g.name,
                "targetFilterQuery": filter(g.devices.iter().map(String::as_str)),
                "targetPercentage": 100,
                "successCondition": condition(plan.success),
                "successAction": success_action(plan.action_of(i)),
                "errorCondition": condition(plan.error),
                "errorAction": error_action,
            })
        })
        .collect();
    json!({
        "name": plan.name,
        "distributionSetId": set,
        "type": "forced",
        "targetFilterQuery": filter(plan.devices()),
        "successCondition": condition(plan.success),
        "successAction": success_action(plan.wave_action),
        "errorCondition": condition(plan.error),
        "errorAction": error_action,
        "groups": groups,
    })
    .to_string()
}

// ---- the command ------------------------------------------------------------------------------

/// The steps. The halt rule goes to `advice` (stderr); the success text is returned.
fn run(
    client: &Client,
    plan: &Plan,
    advice: &mut dyn std::io::Write,
) -> Result<String, FleetError> {
    let row = live_bundle(client, &plan.bundle)?;
    let chip = check_row(&row, plan)?;
    check_devices(client, plan, &chip)?;
    check_name_free(client, &plan.name)?;
    let found = find_set(client, &row)?;
    // Every refusal is behind us. A failing stderr must not stop the command.
    let _ = advice
        .write_all(halt_lines(plan).as_bytes())
        .and_then(|()| advice.flush());
    // From here on, writes: the set only when there is none, then the rollout.
    let set = match found {
        Some(id) => id,
        None => create_set(client, &row, SET_LOST_HINT)?,
    };
    let body = payload(plan, set);
    let answer = client.send(
        &Request::write(Method::Post, ROLLOUTS_PATH, LOST_HINT)
            .with_body("application/json", body.as_bytes())
            .success(201),
    )?;
    let bad = |why: String| FleetError::Lost {
        what: format!("POST {ROLLOUTS_PATH}"),
        reason: format!("the 201 answer is not the new rollout: {why}"),
        hint: "check `fleet rollouts list` before retrying".to_string(),
        answered: true,
    };
    let created = parse_json(&answer)
        .and_then(|v| parse_rollout(&v))
        .map_err(bad)?;
    if created.name != plan.name {
        return Err(bad("it is another rollout".to_string()));
    }
    Ok(format!(
        "created rollout {id} ({name}) from bundle {bn}@{bv} as set {set}: state {state}, not \
         started; start it with `fleet rollouts start {id} --confirm {name}`\n",
        id = created.id,
        name = plan.name,
        bn = plan.bundle.name,
        bv = plan.bundle.version,
        state = created.state,
    ))
}

pub fn create(args: CreateArgs) -> anyhow::Result<ExitCode> {
    let plan = match parse_args(&args) {
        Ok(p) => p,
        // A usage error (exit 2) that does not echo the value.
        Err(message) => Cli::command()
            .error(clap::error::ErrorKind::ValueValidation, message)
            .exit(),
    };
    check_confirm(&plan, &args.confirm)?;
    let client = Access::resolve(args.mgmt_url.as_deref())?.connect()?;
    let text = run(&client, &plan, &mut std::io::stderr().lock())?;
    print(&text)?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::test_client;
    use crate::fleet::tls_fake::{Recorded, Reply, TlsFake};

    fn spec(name: &str, devices: &[&str]) -> GroupSpec {
        GroupSpec {
            name: name.to_string(),
            devices: devices.iter().map(|d| d.to_string()).collect(),
        }
    }

    fn args(groups: Vec<GroupSpec>) -> CreateArgs {
        CreateArgs {
            name: "wave-1".into(),
            bundle: "clock-1.2@1.2.0".into(),
            groups,
            success_threshold: 100,
            error_threshold: 20,
            success_action: SuccessAction::Nextgroup,
            canary_success_action: None,
            confirm: "wave-1:clock-1.2@1.2.0".into(),
            mgmt_url: None,
        }
    }

    fn plan(groups: Vec<GroupSpec>) -> Plan {
        parse_args(&args(groups)).expect("valid plan")
    }

    fn standard() -> Plan {
        plan(vec![
            spec("canary", &["dev-a1"]),
            spec("rest", &["dev-a2", "dev-a3"]),
        ])
    }

    // ---- usage checks -------------------------------------------------------------------

    #[test]
    fn a_valid_command_line_becomes_a_plan() {
        let p = standard();
        assert_eq!(p.bundle.name, "clock-1.2");
        assert_eq!(p.bundle.version, "1.2.0");
        assert_eq!(p.devices().count(), 3);
        assert_eq!(p.expected_confirm(), "wave-1:clock-1.2@1.2.0");
    }

    #[test]
    fn cross_argument_usage_errors_name_the_option_and_never_the_value() {
        let one = || vec![spec("g", &["dev-a1"])];
        let cases: Vec<(&str, CreateArgs, &str)> = vec![
            (
                "duplicate group",
                args(vec![spec("g", &["dev-a1"]), spec("g", &["dev-a2"])]),
                "--group names the same group twice",
            ),
            (
                "duplicate device across groups",
                args(vec![spec("g", &["dev-a1"]), spec("h", &["dev-a1"])]),
                "--group lists a device twice",
            ),
            (
                "duplicate device in a group",
                args(vec![spec("g", &["dev-a1", "dev-a1"])]),
                "--group lists a device twice",
            ),
            (
                "bad device",
                args(vec![spec("g", &["Dev A"])]),
                "--group needs devices",
            ),
            (
                "empty devices",
                args(vec![spec("g", &[])]),
                "--group needs devices",
            ),
            (
                "name with a space",
                CreateArgs {
                    name: "my rollout".into(),
                    ..args(one())
                },
                "--name needs",
            ),
            (
                "empty name",
                CreateArgs {
                    name: String::new(),
                    ..args(one())
                },
                "--name needs",
            ),
            (
                "name of 65",
                CreateArgs {
                    name: "a".repeat(65),
                    ..args(one())
                },
                "--name needs",
            ),
            (
                "bundle without @",
                CreateArgs {
                    bundle: "clock".into(),
                    ..args(one())
                },
                "--bundle is",
            ),
            (
                "bundle without version",
                CreateArgs {
                    bundle: "clock@".into(),
                    ..args(one())
                },
                "--bundle is",
            ),
            (
                "bundle without name",
                CreateArgs {
                    bundle: "@1".into(),
                    ..args(one())
                },
                "--bundle is",
            ),
            (
                "bundle with a filter character",
                CreateArgs {
                    bundle: "a;b@1".into(),
                    ..args(one())
                },
                "--bundle is",
            ),
        ];
        for (what, a, want) in cases {
            let e = parse_args(&a).expect_err(what);
            assert!(e.starts_with(want), "{what}: {e}");
            for value in [&a.name, &a.bundle] {
                assert!(
                    value.is_empty() || !e.contains(value.as_str()),
                    "{what}: {e}"
                );
            }
        }
    }

    #[test]
    fn name_and_bundle_split_at_the_limits() {
        let mut a = args(vec![spec("g", &["dev-a1"])]);
        a.name = "a".repeat(64);
        a.bundle = "a@b@1".into();
        assert!(parse_args(&a).is_err(), "a second @ is not plain");
        a.bundle = "a-b_c.d@1.0-rc_1".into();
        let p = parse_args(&a).expect("64 characters and a plain bundle");
        assert_eq!(p.bundle.version, "1.0-rc_1");
    }

    #[test]
    fn the_group_and_device_caps_are_exact() {
        let group = |i: usize| spec(&format!("g{i}"), &[&format!("d{i:04}")]);
        // The filter limit bites long before the caps: at the cap the filter text is the error.
        let at_cap: Vec<GroupSpec> = (0..MAX_GROUPS).map(group).collect();
        let e = parse_args(&args(at_cap)).expect_err("filter limit");
        assert!(e.contains("the rollout filter would be"), "{e}");
        let over: Vec<GroupSpec> = (0..=MAX_GROUPS).map(group).collect();
        let e = parse_args(&args(over)).expect_err("501 groups");
        assert!(e.contains("more than 500 times"), "{e}");

        let ids = |n: usize| -> Vec<String> { (0..n).map(|i| format!("d{i:04}")).collect() };
        let one_group = |n: usize| {
            vec![GroupSpec {
                name: "g".into(),
                devices: ids(n),
            }]
        };
        let e = parse_args(&args(one_group(MAX_DEVICES))).expect_err("filter limit");
        assert!(!e.contains("more than 500"), "{e}");
        let e = parse_args(&args(one_group(MAX_DEVICES + 1))).expect_err("501 devices");
        assert!(e.contains("more than 500 devices"), "{e}");
    }

    /// `n` distinct device ids of 10 bytes: a filter of `n` of them is `24 * n - 1` bytes.
    fn ids10(from: usize, n: usize) -> Vec<String> {
        (from..from + n).map(|i| format!("dev-{i:06}")).collect()
    }

    #[test]
    fn a_filter_of_1024_bytes_passes_and_one_of_1025_is_refused() {
        // One group of 41 ids of 10 bytes: 41 * 24 - 1 = 1024 for the group and the rollout.
        let one = |devices: Vec<String>| {
            vec![GroupSpec {
                name: "g".into(),
                devices,
            }]
        };
        assert!(parse_args(&args(one(ids10(0, 41)))).is_ok());
        let mut over = ids10(0, 40);
        over.push("dev-0000000".into()); // 11 bytes: 1025
        let e = parse_args(&args(one(over))).expect_err("group filter of 1025");
        assert_eq!(
            e,
            "--group lists so many devices in one group that its filter would be 1 byte over \
             the fleet backend's 1024-byte limit; the rollout needs fewer devices"
        );
        assert!(!e.contains("dev-"), "no value echoed");

        // 41 groups of one device: every group filter is small, the rollout filter is the limit.
        let many = |last: Option<&str>| {
            let mut ids = ids10(0, 41);
            if let Some(l) = last {
                ids[40] = l.to_string();
            }
            ids.into_iter()
                .enumerate()
                .map(|(i, d)| spec(&format!("g{i}"), &[d.as_str()]))
                .collect::<Vec<_>>()
        };
        assert!(parse_args(&args(many(None))).is_ok());
        let e = parse_args(&args(many(Some("dev-0000000")))).expect_err("rollout filter of 1025");
        assert!(
            e.starts_with(
                "--group lists so many devices that the rollout filter would be 1 byte over"
            ),
            "{e}"
        );
    }

    #[test]
    fn a_confirm_mismatch_is_exact_and_whole() {
        let p = standard();
        assert!(check_confirm(&p, "wave-1:clock-1.2@1.2.0").is_ok());
        for bad in [
            "",
            "wave-1",
            "wave-1:clock-1.2@1.2.1",
            "Wave-1:clock-1.2@1.2.0",
            "wave-1:clock-1.2@1.2.0 ",
            "wave-1: clock-1.2@1.2.0",
        ] {
            let e = check_confirm(&p, bad).expect_err(bad);
            assert_eq!(e.exit_code(), 1);
            assert!(
                e.to_string().ends_with("needs wave-1:clock-1.2@1.2.0"),
                "{e}"
            );
        }
    }

    // ---- payload and halt rule ----------------------------------------------------------

    #[test]
    fn the_filters_are_ors_of_controller_ids() {
        assert_eq!(
            filter(["dev-a1", "dev-a2"].into_iter()),
            "controllerId==dev-a1,controllerId==dev-a2"
        );
        assert_eq!(
            filter(standard().devices())
                .matches("controllerId==")
                .count(),
            3
        );
    }

    #[test]
    fn the_payload_is_exactly_this_json() {
        // serde_json writes object keys sorted here, so the text is stable.
        let want = r#"{"distributionSetId":31,"errorAction":{"action":"PAUSE"},"errorCondition":{"condition":"THRESHOLD","expression":"20"},"groups":[{"errorAction":{"action":"PAUSE"},"errorCondition":{"condition":"THRESHOLD","expression":"20"},"name":"canary","successAction":{"action":"NEXTGROUP"},"successCondition":{"condition":"THRESHOLD","expression":"100"},"targetFilterQuery":"controllerId==dev-a1","targetPercentage":100},{"errorAction":{"action":"PAUSE"},"errorCondition":{"condition":"THRESHOLD","expression":"20"},"name":"rest","successAction":{"action":"NEXTGROUP"},"successCondition":{"condition":"THRESHOLD","expression":"100"},"targetFilterQuery":"controllerId==dev-a2,controllerId==dev-a3","targetPercentage":100}],"name":"wave-1","successAction":{"action":"NEXTGROUP"},"successCondition":{"condition":"THRESHOLD","expression":"100"},"targetFilterQuery":"controllerId==dev-a1,controllerId==dev-a2,controllerId==dev-a3","type":"forced"}"#;
        assert_eq!(payload(&standard(), 31), want);
        let body = payload(&standard(), 31);
        for absent in ["amountGroups", "dynamic", "description", "\"force\""] {
            assert!(!body.contains(absent), "{absent}");
        }
    }

    #[test]
    fn the_pause_success_action_is_sent_upper_case_on_the_canary_only() {
        let mut a = args(vec![spec("c", &["dev-a1"]), spec("w", &["dev-a2"])]);
        a.canary_success_action = Some(SuccessAction::Pause);
        let body: Value = serde_json::from_str(&payload(&plan_of(a), 1)).expect("json");
        assert_eq!(body["groups"][0]["successAction"]["action"], "PAUSE");
        assert_eq!(body["groups"][1]["successAction"]["action"], "NEXTGROUP");
        assert_eq!(
            body["successAction"]["action"], "NEXTGROUP",
            "the rollout level is the waves' action"
        );
    }

    #[test]
    fn the_canary_follows_success_action_when_the_flag_is_absent() {
        // Back-compat: the golden body above is byte-identical; here, three groups.
        let a = args(vec![
            spec("c", &["dev-a1"]),
            spec("w", &["dev-a2"]),
            spec("x", &["dev-a3"]),
        ]);
        let body: Value = serde_json::from_str(&payload(&plan_of(a), 1)).expect("json");
        for i in 0..3 {
            assert_eq!(body["groups"][i]["successAction"]["action"], "NEXTGROUP");
        }
        // An explicit nextgroup on the canary changes nothing either.
        let mut a = args(vec![spec("c", &["dev-a1"]), spec("w", &["dev-a2"])]);
        a.canary_success_action = Some(SuccessAction::Nextgroup);
        assert_eq!(
            payload(&plan_of(a), 31),
            payload(
                &plan(vec![spec("c", &["dev-a1"]), spec("w", &["dev-a2"])]),
                31
            )
        );
    }

    #[test]
    fn a_pause_on_the_last_group_is_a_usage_error_naming_that_group() {
        let two = || vec![spec("canary", &["dev-a1"]), spec("rest", &["dev-a2"])];
        let one = || vec![spec("only", &["dev-a1"])];
        let cases: Vec<(&str, CreateArgs, &str)> = vec![
            (
                "waves pause",
                CreateArgs {
                    success_action: SuccessAction::Pause,
                    ..args(two())
                },
                "rest",
            ),
            (
                "waves pause, canary nextgroup",
                CreateArgs {
                    success_action: SuccessAction::Pause,
                    canary_success_action: Some(SuccessAction::Nextgroup),
                    ..args(two())
                },
                "rest",
            ),
            (
                "one group, canary pause",
                CreateArgs {
                    canary_success_action: Some(SuccessAction::Pause),
                    ..args(one())
                },
                "only",
            ),
            (
                "one group, success-action pause, no canary flag",
                CreateArgs {
                    success_action: SuccessAction::Pause,
                    ..args(one())
                },
                "only",
            ),
        ];
        for (what, a, group) in cases {
            let e = parse_args(&a).expect_err(what);
            assert!(
                e.starts_with(&format!("the last group {group} cannot end in a pause")),
                "{what}: {e}"
            );
            assert!(e.contains("--canary-success-action"), "{what}: {e}");
            assert!(!e.contains("dev-a"), "{what}: no device echoed: {e}");
        }
        // Canary pause with a waves nextgroup is the allowed shape.
        let ok = CreateArgs {
            canary_success_action: Some(SuccessAction::Pause),
            ..args(two())
        };
        assert!(parse_args(&ok).is_ok());
    }

    #[test]
    fn the_plan_names_each_groups_own_action() {
        let a = CreateArgs {
            canary_success_action: Some(SuccessAction::Pause),
            ..args(vec![spec("canary", &["dev-a1"]), spec("rest", &["dev-a2"])])
        };
        let lines = halt_lines(&plan_of(a));
        let lines: Vec<&str> = lines.lines().collect();
        assert!(lines[0].starts_with("group canary"), "{lines:?}");
        assert!(lines[0].ends_with("then pause"), "{lines:?}");
        assert!(lines[1].starts_with("group rest"), "{lines:?}");
        assert!(lines[1].ends_with("then nextgroup"), "{lines:?}");
    }

    fn plan_of(a: CreateArgs) -> Plan {
        parse_args(&a).expect("plan")
    }

    fn halt(devices: usize, success: u8, error: u8) -> String {
        let ids: Vec<String> = (0..devices).map(|i| format!("d{i:04}")).collect();
        let mut a = args(vec![GroupSpec {
            name: "g".into(),
            devices: ids,
        }]);
        a.success_threshold = success;
        a.error_threshold = error;
        halt_lines(&plan_of(a))
    }

    #[test]
    fn the_halt_rule_reads_more_than_for_errors_and_at_least_for_success() {
        assert_eq!(
            halt(10, 100, 20),
            "group g (10 devices): halts when more than 20% fail, i.e. at 3 failed device(s); \
             goes on when at least 100% finish, i.e. 10 device(s); then nextgroup\n"
        );
        // T = 0: the first failure halts.
        assert!(halt(10, 100, 0).contains("more than 0% fail, i.e. at 1 failed device(s)"));
        // T = 100: nothing halts.
        assert!(halt(10, 100, 100).contains("never halts on failures"));
        // S = 0: no success is waited for.
        assert!(
            halt(10, 0, 20).contains("goes on without waiting for any success; then nextgroup")
        );
        // S = 100 needs all of them; S = 50 of 3 needs 2 (ceil).
        assert!(halt(3, 100, 20).contains("at least 100% finish, i.e. 3 device(s)"));
        assert!(halt(3, 50, 20).contains("at least 50% finish, i.e. 2 device(s)"));
        // n = 1.
        assert_eq!(
            halt(1, 100, 20),
            "group g (1 device): halts when more than 20% fail, i.e. at 1 failed device(s); \
             goes on when at least 100% finish, i.e. 1 device(s); then nextgroup\n"
        );
    }

    #[test]
    fn the_halt_arithmetic_matches_the_servers_rule_at_every_count() {
        // halts at k failures <=> errors * 100 > T * n.
        for n in 1..=40usize {
            for t in [0usize, 1, 20, 33, 50, 99] {
                let k = t * n / 100 + 1;
                assert!((k * 100) > t * n, "k={k} halts (n={n}, t={t})");
                assert!(((k - 1) * 100) <= t * n, "k-1 does not (n={n}, t={t})");
            }
        }
    }

    // ---- against a fake backend -----------------------------------------------------------

    fn json_reply(status: u16, body: &Value) -> Reply {
        Reply::Answer {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.to_string(),
        }
    }

    fn row(id: u64, chip: Option<&str>, bound: Option<&str>) -> Value {
        json!({
            "id": id, "name": "clock-1.2", "version": "1.2.0", "chip": chip, "artifacts": 1,
            "sizeBytes": null, "sha256": null, "createdAt": 1_795_342_500_000u64,
            "boundTarget": bound, "deletedAt": null,
            "assignedTo": 0, "installedOn": 0, "openActions": 0, "rollouts": 0,
            "downgrade": false, "deletable": true, "blockedBy": []
        })
    }

    #[derive(Clone)]
    struct World {
        rows: Vec<Value>,
        /// Devices the backend knows, with the chip each reported.
        devices: Vec<(&'static str, Option<&'static str>)>,
        sets: Vec<Value>,
        rollouts: Vec<Value>,
        /// Devices whose target view shows an open action.
        pending: Vec<&'static str>,
        /// The status and body of the rollout `POST`'s answer.
        created: (u16, Value),
    }

    fn created_ok() -> Value {
        json!({"id": 12, "name": "wave-1", "status": "creating", "distributionSetId": 31})
    }

    fn world() -> World {
        World {
            rows: vec![row(7, Some("esp32c6"), None)],
            devices: vec![
                ("dev-a1", Some("esp32c6")),
                ("dev-a2", Some("esp32c6")),
                ("dev-a3", Some("esp32c6")),
            ],
            sets: vec![],
            rollouts: vec![],
            pending: vec![],
            created: (201, created_ok()),
        }
    }

    fn set(id: u64, modules: &[u64]) -> Value {
        let mods: Vec<Value> = modules.iter().map(|m| json!({"id": m})).collect();
        json!({"id": id, "name": "clock-1.2", "version": "1.2.0", "modules": mods})
    }

    fn view(rows: &[Value]) -> Value {
        json!({
            "now": 1_795_342_530_000u64, "usedBytes": 1, "maxBytes": 100, "count": 1,
            "maxCount": 64, "total": rows.len(), "nextAfter": null, "bundles": rows
        })
    }

    fn answer(w: &World, rec: &Recorded) -> Reply {
        let path = rec.target.split('?').next().unwrap_or_default();
        match (rec.method.as_str(), path) {
            ("GET", "/rest/v1/fleet/bundles") => json_reply(200, &view(&w.rows)),
            ("GET", "/rest/v1/rollouts") => json_reply(
                200,
                &json!({"content": w.rollouts, "total": w.rollouts.len(), "size": w.rollouts.len()}),
            ),
            ("GET", "/rest/v1/distributionsets") => json_reply(
                200,
                &json!({"content": w.sets, "total": w.sets.len(), "size": w.sets.len()}),
            ),
            ("POST", "/rest/v1/distributionsets") => json_reply(
                201,
                &json!([{"id": 31, "name": "clock-1.2", "version": "1.2.0"}]),
            ),
            ("POST", "/rest/v1/rollouts") => json_reply(w.created.0, &w.created.1),
            ("GET", p) => {
                let rest = p.strip_prefix("/rest/v1/targets/").unwrap_or_default();
                let (id, attributes) = match rest.strip_suffix("/attributes") {
                    Some(id) => (id, true),
                    None => (rest, false),
                };
                match w.devices.iter().find(|(d, _)| *d == id) {
                    None => Reply::status(404, ""),
                    Some((_, chip)) if attributes => match chip {
                        Some(c) => json_reply(200, &json!({"chip": c})),
                        None => json_reply(200, &json!({})),
                    },
                    Some(_) => {
                        let status = if w.pending.contains(&id) {
                            "pending"
                        } else {
                            "in_sync"
                        };
                        json_reply(200, &json!({"controllerId": id, "updateStatus": status}))
                    }
                }
            }
            _ => Reply::status(404, ""),
        }
    }

    fn backend(w: World) -> TlsFake {
        TlsFake::with(Default::default(), move |rec: &Recorded| answer(&w, rec))
    }

    fn go(fake: &TlsFake, plan: &Plan) -> (Result<String, FleetError>, String) {
        let client = test_client(fake).expect("client");
        let mut advice = Vec::new();
        let r = run(&client, plan, &mut advice);
        (r, String::from_utf8_lossy(&advice).into_owned())
    }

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
    fn the_steps_run_in_order_and_the_only_writes_are_the_set_then_the_rollout() {
        let fake = backend(world());
        let (r, advice) = go(&fake, &standard());
        assert_eq!(
            r.expect("created"),
            "created rollout 12 (wave-1) from bundle clock-1.2@1.2.0 as set 31: state creating, \
             not started; start it with `fleet rollouts start 12 --confirm wave-1`\n"
        );
        let t = trace(&fake);
        let t: Vec<(&str, &str)> = t.iter().map(|(m, p)| (m.as_str(), p.as_str())).collect();
        assert_eq!(
            t,
            vec![
                ("GET", "/rest/v1/fleet/bundles"),
                ("GET", "/rest/v1/targets/dev-a1"),
                ("GET", "/rest/v1/targets/dev-a1/attributes"),
                ("GET", "/rest/v1/targets/dev-a2"),
                ("GET", "/rest/v1/targets/dev-a2/attributes"),
                ("GET", "/rest/v1/targets/dev-a3"),
                ("GET", "/rest/v1/targets/dev-a3/attributes"),
                ("GET", "/rest/v1/rollouts"),
                ("GET", "/rest/v1/distributionsets"),
                ("POST", "/rest/v1/distributionsets"),
                ("POST", "/rest/v1/rollouts"),
            ]
        );
        let seen = fake.requests();
        assert!(
            !seen[0].target.contains("deleted=true"),
            "live bundles only"
        );
        let set_body: Value = serde_json::from_slice(&seen[9].body).expect("json");
        assert_eq!(
            set_body,
            json!([{"name": "clock-1.2", "version": "1.2.0", "type": "os", "modules": [{"id": 7}]}])
        );
        assert_eq!(
            String::from_utf8_lossy(&seen[10].body),
            payload(&standard(), 31)
        );
        assert_eq!(advice, halt_lines(&standard()));
        assert!(advice.contains("group canary (1 device)"), "{advice}");
    }

    #[test]
    fn an_existing_set_is_reused_and_only_the_rollout_is_written() {
        let mut w = world();
        w.sets = vec![set(31, &[7])];
        let fake = backend(w);
        go(&fake, &standard()).0.expect("created");
        assert_eq!(writes(&fake), 1);
        assert!(!trace(&fake).contains(&("POST".into(), "/rest/v1/distributionsets".into())));
    }

    #[test]
    fn the_bound_bundle_rule_lets_only_its_own_single_device_through() {
        let bound = |dev: &str| {
            let mut w = world();
            w.rows = vec![row(7, Some("esp32c6"), Some(dev))];
            w
        };
        // Its device alone: fine.
        let alone = plan(vec![spec("g", &["dev-a1"])]);
        go(&backend(bound("dev-a1")), &alone)
            .0
            .expect("bound device alone");
        // A generic bundle with several devices: fine.
        go(&backend(world()), &standard()).0.expect("generic");
        // Its device with others, in one group or two: refused, nothing written.
        for p in [standard(), plan(vec![spec("g", &["dev-a1", "dev-a2"])])] {
            let fake = backend(bound("dev-a1"));
            let e = go(&fake, &p).0.expect_err("bound with others");
            assert!(
                e.to_string().contains(
                    "bundle 7 is bound to device dev-a1: a rollout of several devices cannot use it"
                ),
                "{e}"
            );
            assert_eq!(writes(&fake), 0);
        }
        // Another single device: refused.
        let fake = backend(bound("dev-a2"));
        let e = go(&fake, &alone).0.expect_err("bound elsewhere");
        assert!(
            e.to_string()
                .contains("bound to another device (dev-a2), not dev-a1"),
            "{e}"
        );
        assert_eq!(writes(&fake), 0);
    }

    #[test]
    fn every_refusal_comes_before_the_first_write() {
        type Tweak = fn(&mut World);
        let cases: Vec<(&str, Tweak, &str)> = vec![
            (
                "unknown bundle",
                |w| w.rows = vec![],
                "no live bundle clock-1.2@1.2.0",
            ),
            (
                "several bundles",
                |w| w.rows = vec![row(7, Some("esp32c6"), None), row(8, Some("esp32c6"), None)],
                "2 live bundles are clock-1.2@1.2.0 (ids 7, 8)",
            ),
            (
                "bundle without chip",
                |w| w.rows = vec![row(7, None, None)],
                "bundle 7 has no chip",
            ),
            (
                "unknown device",
                |w| w.devices.retain(|(d, _)| *d != "dev-a2"),
                "no target dev-a2 (group rest): enrol it with `fleet targets create dev-a2`",
            ),
            (
                "open action on the second device",
                |w| w.pending = vec!["dev-a2"],
                "target dev-a2 has an open action",
            ),
            (
                "no chip reported",
                |w| w.devices[0].1 = None,
                "dev-a1 has not reported its chip yet",
            ),
            (
                "wrong chip on the second device",
                |w| w.devices[1].1 = Some("esp32s3"),
                "dev-a2 reports chip esp32s3, the bundle is for esp32c6",
            ),
            (
                "name taken",
                |w| w.rollouts = vec![json!({"id": 3, "name": "wave-1", "status": "finished"})],
                "a rollout named wave-1 already exists",
            ),
            (
                "set with other modules",
                |w| w.sets = vec![set(31, &[7, 8])],
                "holds other modules",
            ),
            (
                "two sets",
                |w| w.sets = vec![set(31, &[7]), set(32, &[7])],
                "more than one distribution set",
            ),
        ];
        for (what, tweak, want) in cases {
            let mut w = world();
            tweak(&mut w);
            let fake = backend(w);
            let (r, advice) = go(&fake, &standard());
            let e = r.expect_err(what);
            assert!(e.to_string().contains(want), "{what}: {e}");
            assert_eq!(e.exit_code(), 1, "{what}");
            assert_eq!(writes(&fake), 0, "{what}: a write came before the refusal");
            assert_eq!(
                advice, "",
                "{what}: the halt rule is printed after the refusals"
            );
        }
    }

    #[test]
    fn another_rollouts_name_is_not_a_clash() {
        let mut w = world();
        w.rollouts = vec![json!({"id": 3, "name": "wave-10", "status": "finished"})];
        go(&backend(w), &standard()).0.expect("created");
    }

    #[test]
    fn a_lost_set_create_answer_stops_before_the_rollout_and_is_sent_once() {
        let w = world();
        let fake = TlsFake::with(Default::default(), move |rec: &Recorded| {
            if rec.method == "POST" && rec.target == "/rest/v1/distributionsets" {
                Reply::Drop
            } else {
                answer(&w, rec)
            }
        });
        let e = go(&fake, &standard()).0.expect_err("lost");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert!(e.to_string().contains("reuses an existing set"), "{e}");
        assert_eq!(writes(&fake), 1);
    }

    #[test]
    fn a_lost_rollout_answer_points_to_the_list_and_is_sent_once() {
        let w = world();
        let fake = TlsFake::with(Default::default(), move |rec: &Recorded| {
            if rec.method == "POST" && rec.target == "/rest/v1/rollouts" {
                Reply::Drop
            } else {
                answer(&w, rec)
            }
        });
        let e = go(&fake, &standard()).0.expect_err("lost");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert!(e.to_string().contains("check `fleet rollouts list`"), "{e}");
        let rollout_posts = trace(&fake)
            .iter()
            .filter(|(m, p)| m == "POST" && p == "/rest/v1/rollouts")
            .count();
        assert_eq!(rollout_posts, 1, "never retried");
    }

    #[test]
    fn a_201_that_is_not_the_new_rollout_is_a_lost_write() {
        for bad in [
            json!({"id": 12, "name": "other", "status": "creating"}),
            json!({"id": 12, "name": "wave-1", "status": "SECRET-STATE"}),
            json!({"name": "wave-1", "status": "creating"}),
            json!([]),
        ] {
            let mut w = world();
            w.created = (201, bad.clone());
            let fake = backend(w);
            let e = go(&fake, &standard()).0.expect_err("unusable answer");
            assert!(
                matches!(e, FleetError::Lost { answered: true, .. }),
                "{bad}: {e:?}"
            );
            assert!(e.to_string().contains("check `fleet rollouts list`"), "{e}");
            assert!(!e.to_string().contains("SECRET-STATE"), "{e}");
        }
    }

    #[test]
    fn a_server_refusal_after_the_set_create_shows_only_the_escaped_message() {
        let mut w = world();
        w.created = (409, json!({"message": "taken\u{1b}[2J"}));
        let fake = backend(w);
        let e = go(&fake, &standard()).0.expect_err("409");
        assert_eq!(e.to_string(), "HTTP 409: taken\\u{1b}[2J");
        assert_eq!(e.exit_code(), 1);
        assert_eq!(
            writes(&fake),
            2,
            "the set is left behind, harmless and reusable"
        );
    }
}
