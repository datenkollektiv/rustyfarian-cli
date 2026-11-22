//! Step patterns: references to earlier captures, own back-references, and what the regex
//! engine must accept from the consumers' Python `re` patterns.

use super::common::*;

const POLES: &str = r#"examples = ["x"]
[[step]]
say = "any pole"
expect = 'dev=\d+\s+(?P<pole>SOUTH|NORTH)'
[[step]]
say = "the other pole"
expect = 'dev=\d+\s+(?!(?P=pole))(?:SOUTH|NORTH)'
reject = 'PANIC (?P=pole)'
"#;

fn one_expect(pattern: &str) -> String {
    format!("examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = '{pattern}'\n")
}

#[test]
fn a_later_step_may_refer_to_an_earlier_capture() {
    assert_eq!(ok(POLES).scenarios[0].steps.len(), 2);
}

#[test]
fn a_reference_without_an_earlier_capture_is_a_config_error() {
    let bad = one_expect("(?!(?P=pole))NORTH");
    let e = fails(&bad);
    assert_eq!(
        e,
        "bench/s3/c.toml step 1: 'expect' refers to (?P=pole), which no earlier step's expect captures"
    );
}

#[test]
fn the_error_names_the_sorted_first_unknown_reference() {
    let e = fails(&one_expect("(?P=zeta) (?P=alpha) (?P=mid)"));
    has(&e, &["refers to (?P=alpha)"]);
}

#[test]
fn a_reference_in_reject_to_an_unknown_capture_is_an_error() {
    let text =
        "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = \"a\"\nreject = 'x (?P=nope)'\n";
    has(&fails(text), &["'reject' refers to (?P=nope)"]);
}

#[test]
fn an_own_group_back_reference_compiles_and_is_left_in_place() {
    // the network consumer's pattern: a group and a back-reference to it in one pattern
    ok(&one_expect(r"(?P<pin>\S+) -> (?P=pin)"));
    ok(&one_expect(r"(?P<d>\d)-(?P=d)"));
}

#[test]
fn own_back_references_work_in_a_later_step_too() {
    let text = "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = 'a (?P<p>\\d)'\n\
        [[step]]\nsay = \"t\"\nexpect = '(?P<q>\\S+) (?P=q) (?P=p)'\n";
    ok(text);
}

#[test]
fn python_constructs_the_consumers_use_compile() {
    for pattern in [
        r"tier=\w+ cycle=(?!(?P<c>\d+)\b)\d+",
        r"(?<!double )click",
        r"(?i)ready",
        r"(?:a|b)+\d{2,3}",
    ] {
        ok(&one_expect(pattern));
    }
}

#[test]
fn a_character_class_that_looks_like_a_reference_loads() {
    ok(&one_expect("[(?P=pole)]+"));
}

#[test]
fn reference_syntax_in_escapes_and_verbose_comments_is_literal() {
    ok(&one_expect(r"\(?P=pole\)"));
    let verbose = "examples = [\"x\"]\n[[step]]\nsay = \"s\"\n\
        expect = \"(?x) NORTH  # unlike (?P=pole)\\n SOUTH\"\n";
    ok(verbose);
}

#[test]
fn a_non_ascii_character_after_a_backslash_does_not_panic() {
    let _ = load_scenario(&one_expect("\\\u{e9}(?P=pole)"));
    let _ = load_scenario(&one_expect("caf\\\u{e9}"));
    let _ = load_scenario(&one_expect("[\u{e9}\\\u{e9}"));
    // and a trailing backslash is an invalid regex, not a crash
    let _ = load_scenario("examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = 'abc\\'\n");
}

#[test]
fn captures_named_by_the_resolved_pattern_are_available_to_later_steps() {
    // step 2 captures a second name; step 3 may use both
    let text = "examples = [\"x\"]\n\
        [[step]]\nsay = \"a\"\nexpect = 'one (?P<a>\\d)'\n\
        [[step]]\nsay = \"b {a}\"\nexpect = 'two (?P<b>\\d) (?P=a)'\n\
        [[step]]\nsay = \"c {a} {b}\"\nexpect = '(?P=a)(?P=b)'\n";
    ok(text);
}

#[test]
fn invalid_regex_messages_show_the_resolved_pattern() {
    let e = fails(&one_expect("(?P<n>x"));
    has(
        &e,
        &["c.toml step 1: invalid regex in 'expect' ('(?P<n>x')"],
    );
}
