//! The portal's form: a scanner for its `<input>` tags, the urlencoded body, and the mapping of
//! the portal's answer to a result. Pure text in, text out; no network here.

use std::fmt;

use anyhow::Context as _;
use fancy_regex::Regex;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use super::PortalError;
use crate::bench_http::safe;

/// What the 400 page's text is cut to.
const MAX_REJECTION_CHARS: usize = 2000;

/// Unreserved characters of `application/x-www-form-urlencoded` stay as they are.
const FORM_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'*')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_');

/// `&lt; &gt; &quot; &#39; &#x27;`, then `&amp;` last, so `&amp;lt;` stays `&lt;`.
fn decode_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

struct Input {
    name: String,
    value: String,
    password: bool,
}

/// The `<input>` tags of the portal's page.
pub struct Form {
    inputs: Vec<Input>,
}

/// Names only: the values include the nonce, which is the portal's access control.
impl fmt::Debug for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.inputs.iter().map(|i| &i.name))
            .finish()
    }
}

impl Form {
    pub fn parse(html: &str) -> anyhow::Result<Form> {
        // A tag ends at the first `>` outside quotes; attributes are name[=value] in any order.
        let tag = Regex::new(r#"(?i)<input\b((?:[^>"']|"[^"]*"|'[^']*')*)>"#)
            .context("internal error: input pattern")?;
        let attr = Regex::new(r#"([^\s"'<>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+)))?"#)
            .context("internal error: attribute pattern")?;
        let mut inputs = Vec::new();
        for tag in tag.captures_iter(html) {
            let tag = tag.context("could not scan the portal's page")?;
            let (mut name, mut value, mut kind) = (None, String::new(), String::new());
            for attr in attr.captures_iter(&tag[1]) {
                let attr = attr.context("could not scan the portal's page")?;
                let text = (2..=4)
                    .find_map(|i| attr.get(i))
                    .map(|m| decode_entities(m.as_str()))
                    .unwrap_or_default();
                match attr[1].to_ascii_lowercase().as_str() {
                    "name" => name = Some(text),
                    "value" => value = text,
                    "type" => kind = text.to_ascii_lowercase(),
                    _ => {}
                }
            }
            if let Some(name) = name.filter(|n| !n.is_empty()) {
                inputs.push(Input {
                    name,
                    value,
                    password: kind == "password",
                });
            }
        }
        Ok(Form { inputs })
    }

    pub fn has(&self, name: &str) -> bool {
        self.inputs.iter().any(|i| i.name == name)
    }

    /// The value the page puts in a field. A password field's value is never reused.
    pub fn prefill(&self, name: &str) -> Option<&str> {
        self.inputs
            .iter()
            .find(|i| i.name == name && !i.password)
            .map(|i| i.value.as_str())
    }

    /// The form's nonce; without one the page is not the setup portal.
    pub fn nonce(&self) -> anyhow::Result<&str> {
        match self.prefill("_nonce") {
            Some(n) if !n.is_empty() => Ok(n),
            _ => anyhow::bail!("the page has no _nonce field: this is not the setup portal"),
        }
    }
}

/// One urlencoded component, space as `+`.
fn enc(s: &str) -> String {
    utf8_percent_encode(s, FORM_ENCODE)
        .to_string()
        .replace("%20", "+")
}

/// `name=value&...` urlencoded, in the order given.
pub fn encode<'a>(fields: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    fields
        .into_iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The secret values of one submission, kept to scrub the portal's answer. Debug never shows them.
/// Each value is scrubbed as given and in its urlencoded forms (`+` and `%20` for a space).
pub struct Secrets(Vec<String>);

impl Secrets {
    pub fn new(values: impl IntoIterator<Item = Option<String>>) -> Secrets {
        let mut all: Vec<String> = Vec::new();
        for v in values.into_iter().flatten().filter(|v| !v.is_empty()) {
            let plus = enc(&v);
            let percent = plus.replace('+', "%20");
            all.push(v);
            all.extend([plus, percent]);
        }
        // Longest first, so a secret that contains another is not left half-scrubbed.
        all.sort_by_key(|s| std::cmp::Reverse(s.len()));
        Secrets(all)
    }

    fn redact(&self, text: &str) -> String {
        self.0.iter().fold(text.to_string(), |t, secret| {
            t.replace(secret.as_str(), "***")
        })
    }
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secrets(<redacted>)")
    }
}

/// The page's text with tags removed, as one line.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// What the portal said in a 400: the text between `<h1>` and `<form`, decoded, scrubbed of
/// every submitted secret, shown safely and cut.
fn rejection_text(body: &str, secrets: &Secrets) -> String {
    // ASCII lowercasing keeps byte offsets, so the indexes are valid in `body` too.
    let lower = body.to_ascii_lowercase();
    let start = lower.find("<h1").unwrap_or(0);
    let end = lower[start..]
        .find("<form")
        .map_or(body.len(), |i| start + i);
    let text = decode_entities(&strip_tags(&body[start..end]));
    let text = secrets.redact(&text);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    safe(&text).chars().take(MAX_REJECTION_CHARS).collect()
}

/// The result of `POST /save`: the line for stdout on success, else the error with its class.
pub fn outcome(
    status: u16,
    body: &str,
    ssid: &str,
    secrets: &Secrets,
) -> Result<String, PortalError> {
    match status {
        200 => Ok(format!(
            "saved: the device restarts and joins \"{}\"",
            safe(ssid)
        )),
        400 => Err(PortalError::refused(format!(
            "the portal rejected the form: {}",
            rejection_text(body, secrets)
        ))),
        403 => Err(PortalError::refused(
            "the portal refused the form's nonce: it restarted in between; run `portal submit` again",
        )),
        409 => Err(PortalError::unknown_outcome(
            "this portal session is already finished and the device is restarting (an earlier \
             submit probably saved); check that it joined before running again",
        )),
        other => Err(PortalError::refused(format!(
            "unexpected answer HTTP {other} from the portal"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<h1>Setup</h1><form method="post" action="/save">
        <input type="hidden" name="_nonce" value="n&amp;1">
        <input name='wifi_ssid' value='My &quot;Net&quot; &amp;lt;'>
        <INPUT value="" TYPE="password" NAME="wifi_pass" />
        <input name=mqtt_uri value=mqtt://h:1883>
        <input type="submit" value="Save">
        </form>"#;

    #[test]
    fn the_scanner_reads_inputs_in_any_attribute_order_and_quote_style() {
        let form = Form::parse(PAGE).expect("form");
        assert_eq!(form.nonce().expect("nonce"), "n&1");
        assert_eq!(form.prefill("wifi_ssid"), Some("My \"Net\" &lt;"));
        assert_eq!(form.prefill("mqtt_uri"), Some("mqtt://h:1883"));
        assert!(form.has("wifi_pass"));
        assert_eq!(
            form.prefill("wifi_pass"),
            None,
            "a password is never reused"
        );
        assert!(!form.has("ddi_token"));
        assert!(!form.has("Save"), "an input without a name is no field");
    }

    #[test]
    fn a_page_without_a_nonce_is_not_the_portal() {
        let form =
            Form::parse(r#"<input name="_nonce" value=""><input name="wifi_ssid">"#).expect("form");
        assert!(form.nonce().is_err());
        assert!(Form::parse("<html></html>").expect("form").nonce().is_err());
    }

    #[test]
    fn a_gt_inside_a_quoted_value_does_not_end_the_tag() {
        let form =
            Form::parse(r#"<input name="a" value="x>y"><input name="b" value="z">"#).expect("form");
        assert_eq!(form.prefill("a"), Some("x>y"));
        assert_eq!(form.prefill("b"), Some("z"));
    }

    #[test]
    fn the_body_is_urlencoded_in_the_given_order() {
        assert_eq!(
            encode([("a", "x y"), ("b", "p&q=r/é"), ("c", "")]),
            "a=x+y&b=p%26q%3Dr%2F%C3%A9&c="
        );
    }

    #[test]
    fn the_answer_maps_to_a_result_and_an_exit_class() {
        let none = Secrets::new([]);
        assert_eq!(
            outcome(200, "", "Net", &none).expect("ok"),
            "saved: the device restarts and joins \"Net\""
        );
        let code = |s| outcome(s, "", "Net", &none).expect_err("err").exit_code();
        assert_eq!((code(400), code(403), code(409), code(500)), (1, 1, 3, 1));
        assert!(
            outcome(500, "", "Net", &none)
                .expect_err("err")
                .to_string()
                .contains("HTTP 500")
        );
    }

    #[test]
    fn a_rejection_is_stripped_decoded_scrubbed_safe_and_cut() {
        let secrets = Secrets::new([Some("hunter2!".to_string()), None, Some(String::new())]);
        let body = "<html><h1>Bad <b>form</b></h1><p>wifi_pass \x1b[31mhunter2&#39;! &amp; hunter2!</p>\
                    <form><input value=\"hunter2!\"></form>";
        let text = rejection_text(body, &secrets);
        assert_eq!(text, "Bad form wifi_pass ?[31mhunter2'! & ***");
        assert!(!text.contains("hunter2!") && !text.contains('\x1b'));
        let long = format!("<h1>{}</h1><form>", "x".repeat(5000));
        assert_eq!(
            rejection_text(&long, &secrets).chars().count(),
            MAX_REJECTION_CHARS
        );
    }

    #[test]
    fn a_reflected_secret_is_scrubbed_in_its_urlencoded_forms_too() {
        let secrets = Secrets::new([Some("p w&d!".to_string())]);
        let body = "<h1>Bad</h1><p>a p+w%26d%21 b p%20w%26d%21 c p w&amp;d! d</p><form>";
        assert_eq!(rejection_text(body, &secrets), "Bad a *** b *** c *** d");
    }

    #[test]
    fn secrets_never_show_in_debug() {
        let secrets = Secrets::new([Some("hunter2!".to_string())]);
        assert!(!format!("{secrets:?}").contains("hunter2"));
    }
}
