//! `fleet rollouts start|pause|resume`: the three state changes of a rollout.
//!
//! Each reads the rollout first and writes only from the one state it is for; the read is the
//! only check, there is no second one after the write. A write is one `POST` without a body,
//! accepted with 200, 202 or 204, sent once and never retried (ADR-008). `start` and `resume`
//! need `--confirm` (typing the name is the brake); `pause` is the brake and needs none.
//!
//! `pause` sends its `POST` once. A 400 on it means the rollout was no longer `running` (the
//! backend says "only a running rollout can be paused"); only the read repeats: if the rollout
//! now is `paused` the pause raced a halt and is as good as done (exit 0), else it is refused.
//!
//! `resume` takes no group: the server decides which group goes on, by hawkBit's
//! `shouldStartNextGroupOnResume`, and `resume_plan` reads the same rule from the groups so that
//! `--confirm` names what the server will really do:
//! 1. the decision group is the last group, in id order, that is not `scheduled`/`ready`;
//! 2. if it is in `error`, or its success action is `PAUSE` and its success condition holds
//!    (`finished * 100 >= threshold * targets`), the server starts the first `scheduled`/`ready`
//!    group: `--confirm` names that group;
//! 3. otherwise no new group starts and resume only continues the groups already running:
//!    `--confirm` names the decision group. Several running groups are normal (threshold below
//!    100%), never a reason to refuse.
//!
//! Refused (exit 1, no write): no group has started; rule 2 applies but no group is left to
//! start; the success action, threshold or counts the rule needs are absent.

use std::process::ExitCode;

use super::{Group, NAME_MAX, Rollout, fetch_groups, fetch_rollout, print, rollout_path};
use crate::fleet::text::{cell, is_hostile};
use crate::fleet::{Access, Client, FleetError, Method, Request};

/// What the backend answers a state change with: 204, a stock hawkBit 200, or 202.
const ACCEPTED: &[u16] = &[200, 202, 204];
/// The answer to a pause of a rollout that is no longer `running`.
const PAUSE_RACE: u16 = 400;
/// What a pause accepts as an answer: the three of `ACCEPTED`, then the race.
const PAUSE_ACCEPTED: &[u16] = &[200, 202, 204, PAUSE_RACE];
/// At most this many running groups are named in the resume text.
const MAX_NAMED: usize = 5;

pub struct StartArgs {
    pub id: u64,
    pub confirm: String,
    pub mgmt_url: Option<String>,
}

pub struct PauseArgs {
    pub id: u64,
    pub mgmt_url: Option<String>,
}

pub struct ResumeArgs {
    pub id: u64,
    pub confirm: String,
    pub mgmt_url: Option<String>,
}

fn refuse(text: String) -> FleetError {
    FleetError::Request(text)
}

/// A rollout or group name the operator can type back: no control or invisible character.
fn typeable(name: &str) -> bool {
    !name.chars().any(is_hostile)
}

fn untypeable(what: &str, id: u64) -> FleetError {
    refuse(format!(
        "{what} of rollout {id} has control or invisible characters and cannot be typed as --confirm; \
         rename it on the fleet backend"
    ))
}

fn mismatch(action: &str, expected: &str) -> FleetError {
    refuse(format!(
        "--confirm does not match: {action} needs {}",
        cell(expected, 2 * NAME_MAX + 1)
    ))
}

/// A refusal because of the state. After a lost answer the retry lands here, so a state that a
/// first attempt may have produced points at `show`.
fn wrong_state(r: &Rollout, only: &str, did: &str, may_be_done: &[&str]) -> FleetError {
    let hint = if may_be_done.contains(&r.state) {
        format!(
            "; if {did} was sent a moment ago it may have worked: check `fleet rollouts show {}`",
            r.id
        )
    } else {
        String::new()
    };
    refuse(format!(
        "rollout {} is {}; only a {only} rollout can be {did}{hint}",
        r.id, r.state
    ))
}

fn post(client: &Client, id: u64, verb: &str) -> Result<(), FleetError> {
    let path = format!("{}/{verb}", rollout_path(id));
    let hint = format!(
        "the request may still have completed: check `fleet rollouts show {id}` before retrying"
    );
    client
        .send(&Request::write(Method::Post, &path, &hint).success_any(ACCEPTED))
        .map(|_| ())
}

pub(crate) fn start_text(client: &Client, id: u64, confirm: &str) -> Result<String, FleetError> {
    let r = fetch_rollout(client, id)?;
    if !typeable(&r.name) {
        return Err(untypeable("the name", id));
    }
    if confirm != r.name {
        return Err(mismatch(&format!("starting rollout {id}"), &r.name));
    }
    if r.state != "ready" {
        return Err(wrong_state(
            &r,
            "ready",
            "started",
            &["starting", "running"],
        ));
    }
    post(client, id, "start")?;
    Ok(format!(
        "started rollout {id} ({})\n",
        cell(&r.name, NAME_MAX)
    ))
}

/// The `POST` of a pause. A 400 is accepted as an answer, not an error: it is read again below.
fn post_pause(client: &Client, id: u64) -> Result<u16, FleetError> {
    let path = format!("{}/pause", rollout_path(id));
    let hint = format!(
        "the request may still have completed: check `fleet rollouts show {id}` before retrying"
    );
    client
        .send_status(&Request::write(Method::Post, &path, &hint).success_any(PAUSE_ACCEPTED))
        .map(|(status, _)| status)
}

pub(crate) fn pause_text(client: &Client, id: u64) -> Result<String, FleetError> {
    let r = fetch_rollout(client, id)?;
    let name = cell(&r.name, NAME_MAX);
    let already = format!("rollout {id} ({name}) is already paused: nothing to do\n");
    match r.state {
        "paused" => Ok(already),
        "running" => {
            if post_pause(client, id)? != PAUSE_RACE {
                return Ok(format!("paused rollout {id} ({name})\n"));
            }
            // The rollout left `running` between the read and the write. One more read, no
            // second POST: a halt that paused it is the outcome asked for.
            let now = fetch_rollout(client, id)?;
            if now.state == "paused" {
                return Ok(already);
            }
            Err(refuse(format!(
                "rollout {id} is {}, not paused: the server refused the pause (HTTP {PAUSE_RACE}); \
                 check `fleet rollouts show {id}`",
                now.state
            )))
        }
        _ => Err(wrong_state(&r, "running", "paused", &[])),
    }
}

/// What a resume does on the server, from the groups as read now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ResumePlan<'a> {
    /// The server starts this group (the first not yet started one).
    Release(&'a Group),
    /// No new group starts; the groups already running go on. `decision` is the last group that
    /// is not `scheduled`/`ready`, the one `--confirm` names.
    Continue {
        decision: &'a Group,
        running: Vec<&'a Group>,
    },
}

fn not_started(g: &Group) -> bool {
    matches!(g.state, "ready" | "scheduled")
}

/// Mirrors hawkBit's `shouldStartNextGroupOnResume` (module header). `groups` are in id order.
pub(crate) fn resume_plan(groups: &[Group]) -> Result<ResumePlan<'_>, FleetError> {
    let decision = groups
        .iter()
        .rfind(|g| !not_started(g))
        .ok_or_else(|| refuse("no group has started: nothing to resume".to_string()))?;
    let missing = |what: &str| {
        refuse(format!(
            "cannot tell which group a resume releases: the last started group ({}) has no {what}",
            cell(&decision.name, NAME_MAX)
        ))
    };
    let starts_next = if decision.state == "error" {
        true
    } else {
        match decision.on_success {
            None => return Err(missing("success action")),
            Some("PAUSE") => {
                if decision.success.is_none() {
                    return Err(missing("success threshold"));
                }
                decision
                    .success_met()
                    .ok_or_else(|| missing("finished and total target counts"))?
            }
            Some(_) => false,
        }
    };
    if starts_next {
        return groups
            .iter()
            .find(|g| not_started(g))
            .map(ResumePlan::Release)
            .ok_or_else(|| {
                refuse(format!(
                    "a resume would start the next group after {}, but no group is scheduled",
                    cell(&decision.name, NAME_MAX)
                ))
            });
    }
    Ok(ResumePlan::Continue {
        decision,
        running: groups.iter().filter(|g| g.state == "running").collect(),
    })
}

/// The running groups in words, escaped, a few by name.
fn running_text(running: &[&Group]) -> String {
    if running.is_empty() {
        return "no group is running now".to_string();
    }
    let named: Vec<String> = running
        .iter()
        .take(MAX_NAMED)
        .map(|g| cell(&g.name, NAME_MAX))
        .collect();
    let more = running.len().saturating_sub(MAX_NAMED);
    let tail = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    let noun = if running.len() == 1 {
        "group"
    } else {
        "groups"
    };
    format!("continues running {noun} {}{tail}", named.join(", "))
}

pub(crate) fn resume_text(client: &Client, id: u64, confirm: &str) -> Result<String, FleetError> {
    let r = fetch_rollout(client, id)?;
    if r.state != "paused" {
        return Err(wrong_state(&r, "paused", "resumed", &["running"]));
    }
    let groups = fetch_groups(client, id)?;
    let plan = resume_plan(&groups)?;
    let named = match &plan {
        ResumePlan::Release(g) => g,
        ResumePlan::Continue { decision, .. } => decision,
    };
    if !typeable(&r.name) {
        return Err(untypeable("the name", id));
    }
    if !typeable(&named.name) {
        return Err(untypeable("the name of the group to resume", id));
    }
    let expected = format!("{}:{}", r.name, named.name);
    if confirm != expected {
        return Err(mismatch(&format!("resuming rollout {id}"), &expected));
    }
    post(client, id, "resume")?;
    let what = match &plan {
        ResumePlan::Release(g) => format!("releases group {}", cell(&g.name, NAME_MAX)),
        ResumePlan::Continue { running, .. } => {
            format!("no new group is released; {}", running_text(running))
        }
    };
    Ok(format!(
        "resumed rollout {id} ({}): {what}\n",
        cell(&r.name, NAME_MAX)
    ))
}

pub fn start(args: StartArgs) -> anyhow::Result<ExitCode> {
    let client = Access::resolve(args.mgmt_url.as_deref())?.connect()?;
    print(&start_text(&client, args.id, &args.confirm)?)?;
    Ok(ExitCode::SUCCESS)
}

pub fn pause(args: PauseArgs) -> anyhow::Result<ExitCode> {
    let client = Access::resolve(args.mgmt_url.as_deref())?.connect()?;
    print(&pause_text(&client, args.id)?)?;
    Ok(ExitCode::SUCCESS)
}

pub fn resume(args: ResumeArgs) -> anyhow::Result<ExitCode> {
    let client = Access::resolve(args.mgmt_url.as_deref())?.connect()?;
    print(&resume_text(&client, args.id, &args.confirm)?)?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::super::{ROLLOUT_STATES, parse_groups};
    use super::*;
    use crate::fleet::test_client;
    use crate::fleet::tls_fake::{Recorded, Reply, TlsFake};

    /// A group of 2 devices with a PAUSE success action and a threshold of 100%: a `finished`
    /// group has both finished, any other has none.
    fn group(id: u64, name: &str, state: &str) -> Value {
        let finished = if state == "finished" { 2 } else { 0 };
        full(id, name, state, "PAUSE", 100, 2, finished)
    }

    fn full(
        id: u64,
        name: &str,
        state: &str,
        action: &str,
        threshold: u32,
        total: u64,
        finished: u64,
    ) -> Value {
        json!({
            "id": id, "name": name, "status": state, "totalTargets": total,
            "totalTargetsPerStatus": {"finished": finished},
            "successCondition": {"condition": "THRESHOLD", "expression": threshold.to_string()},
            "successAction": {"action": action}
        })
    }

    /// A backend with rollout 5 of this name and state, these groups, and this answer to a POST.
    fn backend(name: &str, state: &str, groups: Vec<Value>, post_status: u16) -> TlsFake {
        let name = name.to_string();
        let state = state.to_string();
        TlsFake::with(Default::default(), move |rec: &Recorded| {
            match (
                rec.method.as_str(),
                rec.target.split('?').next().unwrap_or_default(),
            ) {
                ("GET", "/rest/v1/rollouts/5") => {
                    Reply::ok(&json!({"id": 5, "name": name, "status": state}).to_string())
                }
                ("GET", "/rest/v1/rollouts/5/deploygroups") => Reply::ok(
                    &json!({"size": groups.len(), "total": groups.len(), "content": groups})
                        .to_string(),
                ),
                ("POST", _) => Reply::status(post_status, ""),
                _ => Reply::status(404, ""),
            }
        })
    }

    fn posts(fake: &TlsFake) -> Vec<(String, usize)> {
        fake.requests()
            .into_iter()
            .filter(|r| r.method == "POST")
            .map(|r| (r.target, r.body.len()))
            .collect()
    }

    #[test]
    fn start_acts_only_on_a_ready_rollout_and_all_twelve_states_are_covered() {
        for state in ROLLOUT_STATES {
            let fake = backend("wave-a", state, vec![], 204);
            let client = test_client(&fake).expect("client");
            let result = start_text(&client, 5, "wave-a");
            if state == "ready" {
                assert_eq!(result.expect("started"), "started rollout 5 (wave-a)\n");
                assert_eq!(posts(&fake), [("/rest/v1/rollouts/5/start".to_string(), 0)]);
            } else {
                let e = result.expect_err(state).to_string();
                assert!(
                    e.starts_with(&format!(
                        "rollout 5 is {state}; only a ready rollout can be started"
                    )),
                    "{e}"
                );
                assert_eq!(
                    e.contains("fleet rollouts show 5"),
                    matches!(state, "starting" | "running"),
                    "{state}"
                );
                assert!(posts(&fake).is_empty(), "{state}: a refusal sends no POST");
            }
        }
    }

    #[test]
    fn pause_covers_every_state() {
        for state in ROLLOUT_STATES {
            let fake = backend("wave-a", state, vec![], 204);
            let client = test_client(&fake).expect("client");
            let result = pause_text(&client, 5);
            match state {
                "running" => {
                    assert_eq!(result.expect("paused"), "paused rollout 5 (wave-a)\n");
                    assert_eq!(posts(&fake).len(), 1);
                }
                "paused" => {
                    assert_eq!(
                        result.expect("already"),
                        "rollout 5 (wave-a) is already paused: nothing to do\n"
                    );
                    assert!(posts(&fake).is_empty());
                }
                _ => {
                    let e = result.expect_err(state);
                    assert_eq!(e.exit_code(), 1);
                    assert!(
                        e.to_string()
                            .contains("only a running rollout can be paused"),
                        "{e}"
                    );
                    assert!(posts(&fake).is_empty(), "{state}");
                }
            }
        }
    }

    #[test]
    fn resume_covers_every_state() {
        let groups = vec![group(1, "canary", "finished"), group(2, "rest", "ready")];
        for state in ROLLOUT_STATES {
            let fake = backend("wave-a", state, groups.clone(), 204);
            let client = test_client(&fake).expect("client");
            let result = resume_text(&client, 5, "wave-a:rest");
            if state == "paused" {
                assert_eq!(
                    result.expect("resumed"),
                    "resumed rollout 5 (wave-a): releases group rest\n"
                );
                assert_eq!(
                    posts(&fake),
                    [("/rest/v1/rollouts/5/resume".to_string(), 0)]
                );
            } else {
                let e = result.expect_err(state).to_string();
                assert!(e.contains("only a paused rollout can be resumed"), "{e}");
                assert_eq!(
                    e.contains("fleet rollouts show 5"),
                    state == "running",
                    "{state}"
                );
                assert!(posts(&fake).is_empty());
            }
        }
    }

    fn plan_of(groups: Vec<Value>) -> Result<String, String> {
        let parsed = parse_groups(&groups).expect("groups");
        resume_plan(&parsed)
            .map(|p| match p {
                ResumePlan::Release(g) => format!("release {}", g.name),
                ResumePlan::Continue { decision, running } => format!(
                    "continue {} [{}]",
                    decision.name,
                    running
                        .iter()
                        .map(|g| g.name.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            })
            .map_err(|e| e.to_string())
    }

    #[test]
    fn a_pause_action_with_the_condition_met_releases_the_next_group_even_while_running() {
        // The canary is still `running` (the success action PAUSE paused the rollout) and its
        // condition holds: the server starts the next group.
        let mut canary = full(1, "canary", "running", "PAUSE", 100, 2, 2);
        canary["totalTargetsPerStatus"]["running"] = json!(0);
        assert_eq!(
            plan_of(vec![
                canary,
                group(2, "rest", "scheduled"),
                group(3, "last", "scheduled")
            ]),
            Ok("release rest".to_string())
        );
        // Order of the answer is not trusted; `ready` counts as not started.
        assert_eq!(
            plan_of(vec![
                group(3, "c", "scheduled"),
                group(2, "b", "ready"),
                group(1, "a", "finished")
            ]),
            Ok("release b".to_string())
        );
    }

    #[test]
    fn a_pause_action_with_the_condition_not_met_continues_the_running_group() {
        assert_eq!(
            plan_of(vec![
                full(1, "canary", "running", "PAUSE", 100, 2, 1),
                group(2, "rest", "scheduled")
            ]),
            Ok("continue canary [canary]".to_string())
        );
        // The boundary: 1 of 2 finished meets 50%, and 0 of 2 does not meet 1%.
        assert_eq!(
            plan_of(vec![
                full(1, "a", "running", "PAUSE", 50, 2, 1),
                group(2, "b", "scheduled")
            ]),
            Ok("release b".to_string())
        );
        assert_eq!(
            plan_of(vec![
                full(1, "a", "running", "PAUSE", 1, 2, 0),
                group(2, "b", "scheduled")
            ]),
            Ok("continue a [a]".to_string())
        );
    }

    #[test]
    fn a_halt_in_a_later_group_names_the_group_after_the_halted_one() {
        let mut halted = group(2, "rest", "error");
        halted["successAction"] = json!({"action": "NEXTGROUP"});
        assert_eq!(
            plan_of(vec![
                group(1, "canary", "running"),
                halted,
                group(3, "late", "scheduled"),
                group(4, "later", "scheduled")
            ]),
            Ok("release late".to_string())
        );
        // A halt with nothing left to start is refused, and says so.
        let e = plan_of(vec![group(1, "a", "finished"), group(2, "b", "error")])
            .expect_err("nothing scheduled");
        assert!(
            e.contains("start the next group after b, but no group is scheduled"),
            "{e}"
        );
    }

    #[test]
    fn several_running_groups_are_normal_and_continue() {
        let a = full(1, "a", "running", "NEXTGROUP", 50, 4, 1);
        let b = full(2, "b", "running", "NEXTGROUP", 50, 4, 0);
        assert_eq!(
            plan_of(vec![a, b, group(3, "c", "scheduled")]),
            Ok("continue b [a,b]".to_string())
        );
    }

    #[test]
    fn a_nextgroup_action_never_releases_by_itself() {
        // The last started group finished and the rest wait: the server starts nothing.
        assert_eq!(
            plan_of(vec![
                full(1, "a", "finished", "NEXTGROUP", 100, 2, 2),
                group(2, "b", "scheduled")
            ]),
            Ok("continue a []".to_string())
        );
    }

    #[test]
    fn a_resume_that_cannot_be_decided_is_refused_not_guessed() {
        let e = plan_of(vec![group(1, "a", "scheduled"), group(2, "b", "ready")])
            .expect_err("none started");
        assert_eq!(e, "no group has started: nothing to resume");
        assert!(plan_of(vec![]).is_err());

        let strip = |key: &str| {
            let mut g = group(1, "a", "running");
            g.as_object_mut().expect("object").remove(key);
            plan_of(vec![g, group(2, "b", "scheduled")]).expect_err(key)
        };
        assert!(strip("successAction").contains("has no success action"));
        assert!(strip("successCondition").contains("has no success threshold"));
        assert!(strip("totalTargets").contains("has no finished and total target counts"));
        assert!(strip("totalTargetsPerStatus").contains("has no finished and total target counts"));
        // A NEXTGROUP action needs no counts; a group in `error` needs nothing at all.
        let mut bare = json!({"id": 1, "name": "a", "status": "error"});
        assert_eq!(
            plan_of(vec![bare.clone(), group(2, "b", "scheduled")]),
            Ok("release b".to_string())
        );
        bare["status"] = json!("running");
        bare["successAction"] = json!({"action": "NEXTGROUP"});
        assert_eq!(
            plan_of(vec![bare, group(2, "b", "scheduled")]),
            Ok("continue a [a]".to_string())
        );
    }

    #[test]
    fn a_confirm_mismatch_shows_the_expected_text_escaped_and_sends_nothing() {
        let fake = backend(
            "wave-a",
            "paused",
            vec![group(1, "c", "finished"), group(2, "rest", "ready")],
            204,
        );
        let client = test_client(&fake).expect("client");
        let e = resume_text(&client, 5, "wave-a:other")
            .expect_err("mismatch")
            .to_string();
        assert_eq!(
            e,
            "--confirm does not match: resuming rollout 5 needs wave-a:rest"
        );
        let fake = backend("wave-a", "ready", vec![], 204);
        let client = test_client(&fake).expect("client");
        let e = start_text(&client, 5, "wave-b")
            .expect_err("mismatch")
            .to_string();
        assert_eq!(
            e,
            "--confirm does not match: starting rollout 5 needs wave-a"
        );
        assert!(posts(&fake).is_empty());
    }

    #[test]
    fn a_name_that_cannot_be_typed_is_refused_not_quoted() {
        let fake = backend("wave\u{1b}[2J", "ready", vec![], 204);
        let client = test_client(&fake).expect("client");
        let e = start_text(&client, 5, "wave")
            .expect_err("hostile")
            .to_string();
        assert!(e.contains("cannot be typed"), "{e}");
        assert!(!e.contains('\u{1b}'));
        let fake = backend(
            "wave-a",
            "paused",
            vec![group(1, "c", "finished"), group(2, "g\u{202e}x", "ready")],
            204,
        );
        let client = test_client(&fake).expect("client");
        let e = resume_text(&client, 5, "wave-a:g")
            .expect_err("hostile group")
            .to_string();
        assert!(
            e.contains("cannot be typed") && !e.contains('\u{202e}'),
            "{e}"
        );
        assert!(posts(&fake).is_empty());
    }

    #[test]
    fn every_write_accepts_200_202_and_204() {
        for status in [200, 202, 204] {
            let fake = backend("wave-a", "ready", vec![], status);
            let client = test_client(&fake).expect("client");
            start_text(&client, 5, "wave-a").unwrap_or_else(|e| panic!("start {status}: {e}"));
            let fake = backend("wave-a", "running", vec![], status);
            let client = test_client(&fake).expect("client");
            pause_text(&client, 5).unwrap_or_else(|e| panic!("pause {status}: {e}"));
            let fake = backend(
                "wave-a",
                "paused",
                vec![group(1, "c", "finished"), group(2, "g", "ready")],
                status,
            );
            let client = test_client(&fake).expect("client");
            resume_text(&client, 5, "wave-a:g").unwrap_or_else(|e| panic!("resume {status}: {e}"));
        }
        let fake = backend("wave-a", "ready", vec![], 400);
        let client = test_client(&fake).expect("client");
        let e = start_text(&client, 5, "wave-a").expect_err("400");
        assert!(e.to_string().contains("expected 200"), "{e}");
    }

    #[test]
    fn a_lost_answer_is_sent_once_and_points_at_show() {
        let seen = Arc::new(Mutex::new(0usize));
        let counter = Arc::clone(&seen);
        let fake = TlsFake::with(Default::default(), move |rec: &Recorded| {
            if rec.method == "POST" {
                *counter.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                Reply::Drop
            } else {
                Reply::ok(&json!({"id": 5, "name": "wave-a", "status": "ready"}).to_string())
            }
        });
        let client = test_client(&fake).expect("client");
        let e = start_text(&client, 5, "wave-a").expect_err("lost");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert!(e.to_string().contains("fleet rollouts show 5"), "{e}");
        assert_eq!(*seen.lock().unwrap_or_else(|e| e.into_inner()), 1);
    }
    /// A rollout that reads `running` until the pause `POST`, then `after`; the POST answers 400.
    fn racing(after: &'static str, empty_body: bool) -> TlsFake {
        let posted = Arc::new(Mutex::new(false));
        TlsFake::with(Default::default(), move |rec: &Recorded| {
            let mut posted = posted.lock().unwrap_or_else(|e| e.into_inner());
            if rec.method == "POST" {
                *posted = true;
                return Reply::status(
                    400,
                    if empty_body {
                        ""
                    } else {
                        r#"{"message":"only a running rollout can be paused"}"#
                    },
                );
            }
            let state = if *posted { after } else { "running" };
            Reply::ok(&json!({"id": 5, "name": "wave-a", "status": state}).to_string())
        })
    }

    #[test]
    fn a_pause_that_races_a_halt_is_exit_0_after_one_post_and_a_second_read() {
        for empty_body in [false, true] {
            let fake = racing("paused", empty_body);
            let client = test_client(&fake).expect("client");
            assert_eq!(
                pause_text(&client, 5).expect("raced"),
                "rollout 5 (wave-a) is already paused: nothing to do\n"
            );
            assert_eq!(posts(&fake).len(), 1);
            let gets = fake.requests().iter().filter(|r| r.method == "GET").count();
            assert_eq!(gets, 2, "one read before, one after the 400");
        }
    }

    #[test]
    fn a_400_and_a_rollout_that_is_not_paused_is_a_refusal_naming_the_state() {
        for (after, empty_body) in [
            ("running", false),
            ("finished", false),
            ("stopped", false),
            ("running", true),
            ("finished", true),
        ] {
            let fake = racing(after, empty_body);
            let client = test_client(&fake).expect("client");
            let e = pause_text(&client, 5).expect_err(after);
            assert_eq!(e.exit_code(), 1);
            let text = e.to_string();
            assert!(
                text.contains(&format!("rollout 5 is {after}, not paused"))
                    && text.contains("(HTTP 400)")
                    && text.contains("fleet rollouts show 5"),
                "{text}"
            );
            assert_eq!(posts(&fake).len(), 1, "{after}: the POST is never repeated");
        }
    }

    #[test]
    fn a_lost_pause_answer_is_still_one_post_and_other_statuses_keep_their_handling() {
        let fake = TlsFake::with(Default::default(), |rec: &Recorded| {
            if rec.method == "POST" {
                Reply::Drop
            } else {
                Reply::ok(&json!({"id": 5, "name": "wave-a", "status": "running"}).to_string())
            }
        });
        let client = test_client(&fake).expect("client");
        let e = pause_text(&client, 5).expect_err("lost");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert_eq!(posts(&fake).len(), 1);

        let fake = backend("wave-a", "running", vec![], 401);
        let client = test_client(&fake).expect("client");
        assert_eq!(pause_text(&client, 5).expect_err("401").exit_code(), 4);
        let fake = backend("wave-a", "running", vec![], 500);
        let client = test_client(&fake).expect("client");
        assert!(pause_text(&client, 5).is_err());
        assert_eq!(posts(&fake).len(), 1);
    }

    #[test]
    fn the_resume_text_says_what_the_server_will_do() {
        // Several running groups, none released.
        let running = |i: u64, n: &str| full(i, n, "running", "NEXTGROUP", 50, 4, 1);
        let fake = backend(
            "wave-a",
            "paused",
            vec![running(1, "a"), running(2, "b"), group(3, "c", "scheduled")],
            204,
        );
        let client = test_client(&fake).expect("client");
        assert_eq!(
            resume_text(&client, 5, "wave-a:b").expect("continue"),
            "resumed rollout 5 (wave-a): no new group is released; continues running groups a, b\n"
        );
        // Nothing running: said plainly.
        let fake = backend(
            "wave-a",
            "paused",
            vec![
                full(1, "a", "finished", "NEXTGROUP", 100, 2, 2),
                group(2, "b", "scheduled"),
            ],
            204,
        );
        let client = test_client(&fake).expect("client");
        assert_eq!(
            resume_text(&client, 5, "wave-a:a").expect("continue"),
            "resumed rollout 5 (wave-a): no new group is released; no group is running now\n"
        );
        // The confirmation of a group the server will not release is refused, no POST.
        let e = resume_text(&client, 5, "wave-a:b").expect_err("wrong group");
        assert!(e.to_string().ends_with("needs wave-a:a"), "{e}");
        // Many running groups are named up to a cap.
        let many: Vec<Value> = (1..=7).map(|i| running(i, &format!("g{i}"))).collect();
        let fake = backend("wave-a", "paused", many, 204);
        let client = test_client(&fake).expect("client");
        let text = resume_text(&client, 5, "wave-a:g7").expect("continue");
        assert!(text.contains("g1, g2, g3, g4, g5 and 2 more"), "{text}");
    }
}
