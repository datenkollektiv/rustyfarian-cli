//! What `fleet assign` and `fleet rollouts create` share to turn "a bundle by name and version"
//! into something a device can be given: the live bundle row, the chip a device reported, and the
//! distribution set that holds exactly that bundle (found, or created).
//!
//! Moved out of `assign.rs`, not copied: both commands read the same backend-only route
//! (`GET /rest/v1/fleet/bundles`, ADR-008) and run the same set lookup, so one fix reaches both.
//! The set create is the one write both make before their own write; each command keeps every
//! refusal in front of it.

use serde_json::{Value, json};

use super::{BODY_MAX, BundleRow, BundleView, MAX_PAGES, SHOWN_MAX, list_path, parse_view};
use crate::fleet::text::cell;
use crate::fleet::view::{Fields, parse_json};
use crate::fleet::{Client, FleetError, Method, Request, encode_path_segment};
use crate::targets::target_path;

const SETS_PATH: &str = "/rest/v1/distributionsets";
/// The most sets one lookup may return; a `total` beyond what came back is refused.
const SETS_LIMIT: usize = 500;
/// The type of the distribution set the backend expects for a firmware bundle.
const SET_TYPE: &str = "os";

/// A bundle named by what the operator types: `<name>@<version>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BundleRef {
    pub(crate) name: String,
    pub(crate) version: String,
}

/// Server text, escaped and cut for one line.
pub(crate) fn shown(s: &str) -> String {
    cell(s, SHOWN_MAX)
}

/// The characters a bundle name or version may have for the set lookup's filter.
pub(crate) fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The row of this name and version among the live bundles. None or several are refused.
pub(super) fn find_live(
    c: &BundleRef,
    mut page: impl FnMut(Option<u64>) -> Result<BundleView, FleetError>,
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

/// One page of the bundle listing.
pub(super) fn page(
    client: &Client,
    deleted: bool,
    after: Option<u64>,
) -> Result<BundleView, FleetError> {
    let path = list_path(deleted, after);
    let body = client.send(&Request::get(&path).max_body(BODY_MAX))?;
    let value = parse_json(&body).map_err(|why| super::not_a_view(client.base_url(), &why))?;
    parse_view(&value).map_err(|why| super::not_a_view(client.base_url(), &why))
}

/// The one live bundle of this name and version, read over the listing's pages.
pub(crate) fn live_bundle(client: &Client, r: &BundleRef) -> Result<BundleRow, FleetError> {
    find_live(r, |after| page(client, false, after))
}

/// The chip a device reported in its attributes: `None` when it has reported none yet.
pub(crate) fn reported_chip(client: &Client, device: &str) -> Result<Option<String>, FleetError> {
    let path = format!("{}/attributes", target_path(device));
    Ok(match client.get(&path)? {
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
    })
}

/// The chip the device reported must be the chip of the bundle.
pub(crate) fn check_chip(
    client: &Client,
    device: &str,
    bundle_chip: &str,
) -> Result<(), FleetError> {
    match reported_chip(client, device)? {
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

/// The id of the set that holds exactly this bundle, if there is one.
pub(crate) fn find_set(client: &Client, row: &BundleRow) -> Result<Option<u64>, FleetError> {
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
            "distribution set {id} holds other modules than bundle {}: refusing to use it",
            row.id
        ))),
        _ => Err(FleetError::Request(format!(
            "more than one distribution set is named like bundle {}: not guessing which to use",
            row.id
        ))),
    }
}

fn lost(what: String, reason: &str, hint: &str) -> FleetError {
    FleetError::Lost {
        what,
        reason: reason.to_string(),
        hint: hint.to_string(),
        answered: true,
    }
}

/// Create the set of this bundle; the answer must be that one set. `lost_hint` tells the
/// operator what to do when the answer never came or is not usable.
pub(crate) fn create_set(
    client: &Client,
    row: &BundleRow,
    lost_hint: &str,
) -> Result<u64, FleetError> {
    let body = json!([{
        "name": row.name, "version": row.version, "type": SET_TYPE,
        "modules": [{ "id": row.id }]
    }])
    .to_string();
    let answer = client.send(
        &Request::write(Method::Post, SETS_PATH, lost_hint)
            .with_body("application/json", body.as_bytes())
            .success(201),
    )?;
    let what = format!("POST {SETS_PATH}");
    let bad = |why: &str| {
        lost(
            what.clone(),
            &format!("the 201 answer is not a usable set: {why}"),
            lost_hint,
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

/// Find the set of this bundle or create it.
pub(super) fn ensure_set(
    client: &Client,
    row: &BundleRow,
    lost_hint: &str,
) -> Result<u64, FleetError> {
    match find_set(client, row)? {
        Some(id) => Ok(id),
        None => create_set(client, row, lost_hint),
    }
}
