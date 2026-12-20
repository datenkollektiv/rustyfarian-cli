//! `fleet cancel`: cancel one open action of one device, after `--confirm`.
//!
//! The action is read first (`GET /rest/v1/targets/{d}/actions/{a}`), then `DELETE`d without a
//! query, so never forced. The read tells the two reasons a server answers 405 apart: the action
//! is already cancelling (exit 0: a repeat in a recipe succeeds) or it is already over (exit 1:
//! a cancel that cannot happen fails). A 405 is read again and mapped to the same two outcomes;
//! when the read cannot tell, it is a refusal. The `DELETE` is sent once, never retried.

use std::process::ExitCode;

use serde_json::Value;

use crate::fleet::text::cell;
use crate::fleet::view::parse_json;
use crate::fleet::{Access, Client, FleetError, Method, Request, encode_path_segment};
use crate::rollouts::print;

/// Action states shown in a message; any other value is never echoed.
const KNOWN_STATES: [&str; 6] = [
    "running",
    "retrieved",
    "canceling",
    "canceled",
    "finished",
    "error",
];
/// States in which an action is over.
const CLOSED_STATES: [&str; 3] = ["finished", "error", "canceled"];

pub struct CancelArgs {
    pub device: String,
    pub action: u64,
    pub confirm: String,
    pub mgmt_url: Option<String>,
}

/// What the action's own view says about cancelling it.
#[derive(Debug, PartialEq, Eq)]
enum ActionState {
    Cancelling,
    /// Over, with its state when that is a known one.
    Closed(Option<&'static str>),
    Open,
}

fn known_state(view: &Value) -> Option<&'static str> {
    let status = view.get("status").and_then(Value::as_str)?;
    KNOWN_STATES.iter().copied().find(|k| *k == status)
}

fn classify(view: &Value) -> ActionState {
    let is = |key: &str, want: &str| view.get(key).and_then(Value::as_str) == Some(want);
    if is("status", "canceling") || is("detailStatus", "canceling") {
        return ActionState::Cancelling;
    }
    let status = view.get("status").and_then(Value::as_str);
    let inactive = view.get("active").and_then(Value::as_bool) == Some(false);
    if inactive || status.is_some_and(|s| CLOSED_STATES.contains(&s)) {
        return ActionState::Closed(known_state(view));
    }
    ActionState::Open
}

fn action_path(device: &str, action: u64) -> String {
    format!(
        "/rest/v1/targets/{}/actions/{action}",
        encode_path_segment(device)
    )
}

/// The outcome of a cancel that did not fail: a line for stdout.
type Outcome = Result<String, FleetError>;

fn read_action(client: &Client, device: &str, action: u64) -> Result<ActionState, FleetError> {
    let path = action_path(device, action);
    let (status, body) = client.get(&path)?;
    if status == 404 {
        return Err(FleetError::Request(format!(
            "the fleet backend does not know action {action} of device {}; check the ids (HTTP 404)",
            cell(&format!("{device:?}"), 80)
        )));
    }
    client.check_status(&path, status)?;
    let view =
        parse_json(&body).map_err(|why| FleetError::Request(format!("GET {path}: {why}")))?;
    if !view.is_object() {
        return Err(FleetError::Request(format!(
            "GET {path}: the answer is not a JSON object"
        )));
    }
    Ok(classify(&view))
}

fn already_cancelling(device: &str, action: u64) -> String {
    format!("action {action} of {device} is already cancelling\n")
}

fn already_over(device: &str, action: u64, state: Option<&str>) -> FleetError {
    let shown = state.map_or_else(String::new, |s| format!(" (state {s})"));
    FleetError::Request(format!(
        "action {action} of {device} is already finished{shown}: nothing to cancel"
    ))
}

/// `--confirm` is `<device>:<action>`; the action is read as a number, so `007` is 7. Split at
/// the last `:`, as a device id may hold one.
fn confirmed(confirm: &str, device: &str, action: u64) -> bool {
    confirm
        .rsplit_once(':')
        .and_then(|(d, a)| {
            (!a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()))
                .then(|| a.parse::<u64>().ok().map(|a| (d, a)))
                .flatten()
        })
        .is_some_and(|(d, a)| d == device && a == action)
}

pub(crate) fn cancel_outcome(client: &Client, args: &CancelArgs) -> Outcome {
    let (device, action) = (args.device.as_str(), args.action);
    match read_action(client, device, action)? {
        ActionState::Cancelling => return Ok(already_cancelling(device, action)),
        ActionState::Closed(state) => return Err(already_over(device, action, state)),
        ActionState::Open => {}
    }
    let path = action_path(device, action);
    let hint =
        format!("the action may be cancelling: check `fleet actions {device} --action {action}`");
    let request = Request::write(Method::Delete, &path, &hint).success_any(&[204, 405]);
    match client.send_status(&request)?.0 {
        204 => Ok(format!(
            "cancel requested for action {action} of {device}: the device acknowledges it; see `fleet actions {device}`\n"
        )),
        _ => match read_action(client, device, action)? {
            ActionState::Cancelling => Ok(already_cancelling(device, action)),
            ActionState::Closed(state) => Err(already_over(device, action, state)),
            ActionState::Open => Err(FleetError::Request(format!(
                "the server refuses to cancel action {action} of {device} (HTTP 405) and the action state does not say why"
            ))),
        },
    }
}

pub fn cancel(args: CancelArgs) -> anyhow::Result<ExitCode> {
    if !confirmed(&args.confirm, &args.device, args.action) {
        return Err(FleetError::Request(format!(
            "--confirm does not match: cancelling action {} of {} needs {}:{}",
            args.action, args.device, args.device, args.action
        ))
        .into());
    }
    let client = Access::resolve(args.mgmt_url.as_deref())?.connect()?;
    print(&cancel_outcome(&client, &args)?)?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::fleet::test_client;
    use crate::fleet::tls_fake::{Recorded, Reply, TlsFake};

    const ACTION: &str = "/rest/v1/targets/dev-a1/actions/5";

    fn args() -> CancelArgs {
        CancelArgs {
            device: "dev-a1".into(),
            action: 5,
            confirm: "dev-a1:5".into(),
            mgmt_url: None,
        }
    }

    #[test]
    fn the_classification_table() {
        for (view, want) in [
            (
                json!({"status": "canceling", "active": true}),
                ActionState::Cancelling,
            ),
            (
                json!({"status": "running", "detailStatus": "canceling"}),
                ActionState::Cancelling,
            ),
            (
                json!({"status": "finished"}),
                ActionState::Closed(Some("finished")),
            ),
            (
                json!({"status": "error", "active": false}),
                ActionState::Closed(Some("error")),
            ),
            (
                json!({"status": "canceled"}),
                ActionState::Closed(Some("canceled")),
            ),
            (
                json!({"status": "running", "active": false}),
                ActionState::Closed(Some("running")),
            ),
            (
                json!({"status": "weird", "active": false}),
                ActionState::Closed(None),
            ),
            (
                json!({"status": "running", "active": true}),
                ActionState::Open,
            ),
            (json!({"status": "retrieved"}), ActionState::Open),
            (json!({"status": "something-new"}), ActionState::Open),
            (json!({}), ActionState::Open),
        ] {
            assert_eq!(classify(&view), want, "{view}");
        }
    }

    #[test]
    fn the_confirmation_normalises_the_action() {
        assert!(confirmed("dev-a1:5", "dev-a1", 5));
        assert!(confirmed("dev-a1:005", "dev-a1", 5));
        for bad in [
            "dev-a1:6",
            "dev-a2:5",
            "dev-a1",
            "dev-a1:",
            "dev-a1:x",
            ":5",
            "dev-a1:5:",
            "dev-a1:-5",
        ] {
            assert!(!confirmed(bad, "dev-a1", 5), "{bad}");
        }
        assert!(confirmed("urn:x:5", "urn:x", 5));
    }

    /// An action that answers each GET from `views` in turn (the last one repeats) and every
    /// DELETE with `delete_status`.
    fn backend(views: Vec<(u16, Value)>, delete_status: u16) -> TlsFake {
        let reads = Arc::new(Mutex::new(0usize));
        TlsFake::with(Default::default(), move |rec: &Recorded| {
            match rec.method.as_str() {
                "GET" => {
                    let mut n = reads.lock().unwrap_or_else(|e| e.into_inner());
                    let (status, body) = &views[(*n).min(views.len() - 1)];
                    *n += 1;
                    Reply::status(*status, &body.to_string())
                }
                _ => Reply::status(delete_status, &"x".repeat(64 * 1024)),
            }
        })
    }

    fn deletes(fake: &TlsFake) -> Vec<String> {
        fake.requests()
            .into_iter()
            .filter(|r| r.method == "DELETE")
            .map(|r| r.target)
            .collect()
    }

    #[test]
    fn an_open_action_is_deleted_without_a_query() {
        let fake = backend(
            vec![(200, json!({"status": "running", "active": true}))],
            204,
        );
        let client = test_client(&fake).expect("client");
        let out = cancel_outcome(&client, &args()).expect("cancelled");
        assert!(
            out.starts_with("cancel requested for action 5 of dev-a1"),
            "{out}"
        );
        assert_eq!(deletes(&fake), [ACTION]);
    }

    #[test]
    fn an_already_cancelling_action_is_exit_0_and_sends_no_delete() {
        let fake = backend(vec![(200, json!({"status": "canceling"}))], 204);
        let client = test_client(&fake).expect("client");
        let out = cancel_outcome(&client, &args()).expect("ok");
        assert_eq!(out, "action 5 of dev-a1 is already cancelling\n");
        assert!(deletes(&fake).is_empty());
    }

    #[test]
    fn a_finished_action_is_refused_with_its_state_and_sends_no_delete() {
        let fake = backend(vec![(200, json!({"status": "finished"}))], 204);
        let client = test_client(&fake).expect("client");
        let e = cancel_outcome(&client, &args()).expect_err("over");
        assert_eq!(
            e.to_string(),
            "action 5 of dev-a1 is already finished (state finished): nothing to cancel"
        );
        assert_eq!(e.exit_code(), 1);
        assert!(deletes(&fake).is_empty());
    }

    #[test]
    fn a_405_is_read_again_and_mapped() {
        let open = (200, json!({"status": "running", "active": true}));
        let cases = [
            (
                json!({"status": "canceling"}),
                Ok("action 5 of dev-a1 is already cancelling\n"),
            ),
            (
                json!({"status": "finished"}),
                Err("action 5 of dev-a1 is already finished (state finished): nothing to cancel"),
            ),
            (
                json!({"status": "running", "active": true}),
                Err(
                    "the server refuses to cancel action 5 of dev-a1 (HTTP 405) and the action state does not say why",
                ),
            ),
            (
                json!({"status": "unheard-of", "active": true}),
                Err("(HTTP 405) and the action state does not say why"),
            ),
        ];
        for (second, want) in cases {
            let fake = backend(vec![open.clone(), (200, second)], 405);
            let client = test_client(&fake).expect("client");
            let got = cancel_outcome(&client, &args());
            match want {
                Ok(text) => assert_eq!(got.expect("ok"), text),
                Err(needle) => {
                    let e = got.expect_err("refused");
                    assert!(e.to_string().contains(needle), "{e}");
                    assert_eq!(e.exit_code(), 1);
                }
            }
            assert_eq!(
                deletes(&fake),
                [ACTION],
                "one DELETE, a large 405 body unread"
            );
        }
    }

    #[test]
    fn a_vanished_or_failing_action_on_the_second_read() {
        let open = (200, json!({"status": "running"}));
        let fake = backend(vec![open.clone(), (404, json!({}))], 405);
        let client = test_client(&fake).expect("client");
        let e = cancel_outcome(&client, &args()).expect_err("404");
        assert_eq!(
            e.to_string(),
            "the fleet backend does not know action 5 of device \"dev-a1\"; check the ids (HTTP 404)"
        );
        let fake = backend(vec![open, (500, json!({}))], 405);
        let client = test_client(&fake).expect("client");
        let e = cancel_outcome(&client, &args()).expect_err("500");
        assert!(e.to_string().contains("answered HTTP 500"), "{e}");
    }

    #[test]
    fn an_unknown_action_is_one_message_naming_both() {
        let fake = backend(vec![(404, json!({}))], 204);
        let client = test_client(&fake).expect("client");
        let e = cancel_outcome(&client, &args()).expect_err("404");
        assert!(e.to_string().contains("action 5 of device"), "{e}");
        assert!(deletes(&fake).is_empty());
    }

    #[test]
    fn a_lost_delete_is_sent_once_and_points_at_the_history() {
        let fake = TlsFake::with(Default::default(), |rec: &Recorded| {
            if rec.method == "DELETE" {
                Reply::Drop
            } else {
                Reply::ok(&json!({"status": "running"}).to_string())
            }
        });
        let client = test_client(&fake).expect("client");
        let e = cancel_outcome(&client, &args()).expect_err("lost");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert!(
            e.to_string().contains("fleet actions dev-a1 --action 5"),
            "{e}"
        );
        assert_eq!(deletes(&fake).len(), 1);
    }
}
