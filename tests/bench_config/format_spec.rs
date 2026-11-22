//! Placeholders in prompts and commands: `str.format` grammar, nesting, conversions and specs.

use super::common::*;

const LEARN_IP: &str = "[[step]]\nsay = \"learn\"\nexpect = 'ip (?P<ip>\\S+)'\n";

/// A scenario whose second step puts `value` into `key` (say, confirm, probe or run).
fn nested_step(key: &str, value: &str) -> String {
    let body = match key {
        "say" => format!("say = \"{value}\"\nexpect = \"a\"\n"),
        "confirm" => format!("say = \"s\"\nconfirm = \"{value}\"\n"),
        "probe" => format!("say = \"s\"\nprobe = [\"watch\", \"{value}\"]\nexpect = \"a\"\n"),
        _ => format!("say = \"s\"\nrun = [\"pub\", \"{value}\"]\nexpect = \"a\"\n"),
    };
    format!("examples = [\"x\"]\n{LEARN_IP}[[step]]\n{body}")
}

fn say(value: &str) -> String {
    format!("examples = [\"x\"]\n[[step]]\nsay = \"{value}\"\nexpect = \"a\"\n")
}

#[test]
fn a_prompt_without_braces_or_with_doubled_braces_is_literal() {
    assert_eq!(
        ok(&scenario(&["confirm = \"ok?\""])).scenarios[0].steps[0].say,
        "s"
    );
    let text = "examples = [\"x\"]\n[[step]]\nsay = \"set {{x}}\"\nconfirm = \"is {{y}} up?\"\n";
    let step = &ok(text).scenarios[0].steps[0];
    assert_eq!(step.say, "set {{x}}"); // rendering is a run-time concern
    assert_eq!(step.confirm.as_deref(), Some("is {{y}} up?"));
}

#[test]
fn unknown_names_are_rejected_with_the_sorted_allowed_list() {
    let e = fails(&say("plug {typo}"));
    assert_eq!(
        e,
        "bench/s3/c.toml step 1: say: unknown placeholder {typo}; \
         allowed: ['board', 'chip', 'example', 'mac', 'port']"
    );
    has(
        &fails(&scenario(&["confirm = \"is {typo} lit?\""])),
        &["unknown placeholder {typo}"],
    );
}

#[test]
fn the_first_unknown_name_in_text_order_is_reported() {
    let e = fails(&say("{zeta} {alpha}"));
    has(&e, &["unknown placeholder {zeta}"]);
    let e = fails(&say("{port} {b} {a}"));
    has(&e, &["unknown placeholder {b}"]);
}

#[test]
fn the_allowed_list_includes_earlier_captures_sorted() {
    let text =
        format!("examples = [\"x\"]\n{LEARN_IP}[[step]]\nsay = \"{{nope}}\"\nexpect = \"a\"\n");
    has(
        &fails(&text),
        &["allowed: ['board', 'chip', 'example', 'ip', 'mac', 'port']"],
    );
}

#[test]
fn bad_braces_are_rejected_for_say_and_confirm() {
    for key in ["say", "confirm"] {
        for prompt in ["{example", "x}", "{}", "{0}", "{a.b}", "{a[0]}"] {
            let text = if key == "say" {
                say(prompt)
            } else {
                format!("examples = [\"x\"]\n[[step]]\nsay = \"s\"\nconfirm = \"{prompt}\"\n")
            };
            let e = fails(&text);
            has(&e, &["c.toml step 1", "placeholder"]);
        }
    }
}

#[test]
fn whole_field_names_are_compared_with_the_allowed_set() {
    has(&fails(&say("{a.b}")), &["unknown placeholder {a.b}"]);
    has(&fails(&say("{a[0]}")), &["unknown placeholder {a[0]}"]);
    has(&fails(&say("{port.x}")), &["unknown placeholder {port.x}"]);
    has(&fails(&say("{}")), &["unknown placeholder {}"]);
    has(&fails(&say("{0}")), &["unknown placeholder {0}"]);
    has(&fails(&say("{!r}")), &["unknown placeholder {}"]);
}

#[test]
fn a_bad_brace_message_quotes_the_text_and_the_python_error() {
    has(
        &fails(&say("go {example")),
        &["bad placeholder in 'go {example': expected '}' before end of string"],
    );
    has(
        &fails(&say("x}")),
        &["Single '}' encountered in format string"],
    );
    has(
        &fails(&say("x{")),
        &["Single '{' encountered in format string"],
    );
    has(&fails(&say("{a{b}}")), &["unexpected '{' in field name"]);
    has(
        &fails(&say("{port!rx}")),
        &["expected ':' after conversion specifier"],
    );
    has(&fails(&say("{port:x")), &["unmatched '{' in format spec"]);
}

#[test]
fn a_bracket_in_a_field_name_skips_to_the_closing_bracket() {
    // `}` and `:` inside [...] do not end the name
    has(&fails(&say("{a[}]}")), &["unknown placeholder {a[}]}"]);
    has(&fails(&say("{a[:]}")), &["unknown placeholder {a[:]}"]);
}

#[test]
fn a_bad_format_spec_or_conversion_is_rejected() {
    for value in ["{port:d}", "{port!x}"] {
        has(
            &fails(&say(&format!("Plug into {value}"))),
            &["bad placeholder"],
        );
    }
    has(
        &fails(&say("{port!x}")),
        &["Unknown conversion specifier x"],
    );
    has(
        &fails(&say("{port:d}")),
        &["Unknown format code 'd' for object of type 'str'"],
    );
}

#[test]
fn a_placeholder_nested_in_a_format_spec_is_rejected_before_unknown_names() {
    for key in ["say", "confirm", "probe", "run"] {
        for value in ["{example:{mac}<10}", "{port:{ip}}", "{board:{example}}"] {
            let e = fails(&nested_step(key, value));
            has(
                &e,
                &["nested placeholder", "a format spec cannot contain a field"],
            );
        }
        // nested is checked before the unknown name
        let e = fails(&nested_step(key, "{nope:{mac}}"));
        has(&e, &["nested placeholder"]);
    }
}

#[test]
fn a_placeholder_nested_in_a_hook_format_spec_is_rejected() {
    for (line, label) in [
        ("setup = [[\"up\", \"{example:{board}}\"]]", "setup"),
        ("teardown = [[\"down\", \"{port:{chip}}\"]]", "teardown"),
    ] {
        let e = fails_with(BENCH, &hooked(&[line]));
        has(&e, &[&format!("{label}[0]"), "nested placeholder"]);
    }
}

#[test]
fn plain_specs_and_conversions_still_load() {
    for key in ["say", "probe", "run"] {
        for value in [
            "{port:>5}",
            "{ip!r}",
            "{port!s:*^10.3}",
            "{port:05}",
            "{port!a}",
            "{port:<}",
            "{port:.2s}",
        ] {
            ok(&nested_step(key, value));
        }
    }
}

#[test]
fn the_str_spec_mini_language_is_checked_like_python() {
    for good in [
        ":", ":>5", ":*^10", ":<", ":05", ":.3", ":10.3", ":s", ":>10.2s", ":x<5", ":0", ":^",
    ] {
        ok(&say(&format!("{{port{good}}}")));
    }
    for bad in [
        ":=5", ":+", ":-5", ": 5", ":z", ":#", ":5,", ":5_", ":.", ":d", ":xyz", ":5.3x", ":,d",
        ":e", ":%", ":5,_", ":0=5", ":+5",
    ] {
        let e = fails(&say(&format!("{{port{bad}}}")));
        has(&e, &["bad placeholder in"]);
    }
}

#[test]
fn spec_errors_carry_python_messages() {
    has(
        &fails(&say("{port:=5}")),
        &["'=' alignment not allowed in string format specifier"],
    );
    has(
        &fails(&say("{port:+}")),
        &["Sign not allowed in string format specifier"],
    );
    has(
        &fails(&say("{port: }")),
        &["Space not allowed in string format specifier"],
    );
    has(
        &fails(&say("{port:z}")),
        &["Negative zero coercion (z) not allowed in format specifier"],
    );
    has(
        &fails(&say("{port:#}")),
        &["Alternate form (#) not allowed in string format specifier"],
    );
    has(&fails(&say("{port:5,}")), &["Cannot specify ',' with 's'."]);
    has(&fails(&say("{port:5_}")), &["Cannot specify '_' with 's'."]);
    has(
        &fails(&say("{port:.}")),
        &["Format specifier missing precision"],
    );
    has(
        &fails(&say("{port:xyz}")),
        &["Invalid format specifier 'xyz' for object of type 'str'"],
    );
    has(
        &fails(&say("{port:99999999999999999999}")),
        &["Too many decimal digits in format string"],
    );
}

#[test]
fn the_dry_run_applies_the_spec_to_the_converted_string() {
    // `!r` still yields a str, so the str spec rules apply
    has(&fails(&say("{port!r:d}")), &["Unknown format code 'd'"]);
    ok(&say("{port!r:>8}"));
}

#[test]
fn setup_rejects_port_with_its_index_and_the_allowed_names() {
    let text = hooked(&["setup = [[\"a\"], [\"b\"], [\"c\", \"{port}\"]]"]);
    let e = fails_with(BENCH, &text);
    has(
        &e,
        &["setup[2]: unknown placeholder {port}; allowed: ['board', 'example']"],
    );
}
