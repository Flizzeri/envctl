#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_config::{EnvVarName, HIDDEN_NOTE, RedactError, redact, shown_but_absent};

fn names(n: &[&str]) -> Vec<EnvVarName> {
    n.iter().map(|s| EnvVarName::new(s).unwrap()).collect()
}

fn r(input: &str) -> String {
    redact(input.as_bytes(), &[]).unwrap()
}

fn rs(input: &str, show: &[&str]) -> String {
    redact(input.as_bytes(), &names(show)).unwrap()
}

fn refused(input: &[u8]) -> RedactError {
    redact(input, &[]).expect_err("must be refused")
}

#[test]
fn the_hidden_note_is_the_specified_text() {
    assert_eq!(
        HIDDEN_NOTE,
        "This path is hidden on purpose. Its real contents are not available to you. Ask the user if you need something from it.\n"
    );
}

// ---- refused ----

#[test]
fn over_one_mebibyte_is_refused() {
    let ok = vec![b'#'; 1024 * 1024];
    assert!(redact(&ok, &[]).is_ok());
    let big = vec![b'#'; 1024 * 1024 + 1];
    let e = refused(&big);
    assert_eq!(e.line, None);
}

#[test]
fn invalid_utf8_is_refused_with_its_line() {
    let e = refused(b"A=1\nB=\xff\n");
    assert_eq!(e.line, Some(2));
}

#[test]
fn a_nul_byte_is_refused_with_its_line() {
    let e = refused(b"A=1\n\nB=a\0b\n");
    assert_eq!(e.line, Some(3));
}

#[test]
fn lines_that_are_not_blank_comment_or_assignment_are_refused() {
    for bad in [
        "just text",
        "1BAD=x",
        "KEY value",
        "=x",
        "export KEY",
        "A-B=1",
    ] {
        let e = refused(format!("OK=1\n{bad}\n").as_bytes());
        assert_eq!(e.line, Some(2), "{bad}");
    }
}

#[test]
fn an_unclosed_quote_is_refused_at_its_opening_line() {
    for q in ['"', '\'', '`'] {
        let e = refused(format!("A=1\nB={q}never\nclosed\n").as_bytes());
        assert_eq!(e.line, Some(2), "{q}");
    }
}

#[test]
fn an_error_never_shows_the_files_content() {
    let secret = "s3cr3t-d1stinct1ve";
    let inputs = [
        format!("A=1\n{secret} is not an assignment\n"),
        format!("A=1\n1{secret}=x\n"),
        format!("A=1\nB=\"{secret}\nunclosed\n"),
        format!("A=1\nB=\u{1}\0{secret}\n"),
    ];
    for i in inputs {
        let e = refused(i.as_bytes());
        assert!(!e.to_string().contains(secret), "{e}");
        assert!(!format!("{e:?}").contains(secret), "{e:?}");
        assert!(e.to_string().contains(&e.line.unwrap().to_string()), "{e}");
    }
    let mut bad = format!("A=1\n{secret}\n").into_bytes();
    bad.push(0xff);
    let e = refused(&bad);
    assert!(!e.to_string().contains(secret), "{e}");
}

// ---- blank and comment lines ----

#[test]
fn blank_lines_stay_empty_and_comments_become_empty() {
    let out = r("# top\n\n   \t\n   # indented\nA=1\n");
    assert_eq!(out, "\n\n\n\nA=REDACTED\n");
    assert_eq!(out.lines().count(), 5);
}

// ---- assignments ----

#[test]
fn values_are_redacted() {
    assert_eq!(r("KEY=value\n"), "KEY=REDACTED\n");
    assert_eq!(r("export KEY=value\n"), "export KEY=REDACTED\n");
    assert_eq!(r("KEY=\n"), "KEY=REDACTED\n");
    assert_eq!(r("KEY=\"\"\n"), "KEY=REDACTED\n");
    assert_eq!(r("_a1=x=y\n"), "_a1=REDACTED\n");
}

#[test]
fn blanks_are_accepted_and_normalised_away() {
    assert_eq!(r("  \tKEY = value\n"), "KEY=REDACTED\n");
    assert_eq!(r("  export \t KEY\t=\tvalue\n"), "export KEY=REDACTED\n");
}

#[test]
fn a_name_starting_with_export_is_just_a_name() {
    assert_eq!(
        r("export=1\nexported=2\nexport =3\n"),
        "export=REDACTED\nexported=REDACTED\nexport=REDACTED\n"
    );
}

#[test]
fn a_quote_after_blanks_following_the_equals_sign_still_opens_a_quote() {
    assert_eq!(r("A= \"x\ny\"\nB=1\n"), "A=REDACTED\n\nB=REDACTED\n");
}

// ---- show ----

#[test]
fn a_shown_name_is_copied_verbatim() {
    let input = "  export PORT = 8080 # web\nTOKEN=abc\n";
    assert_eq!(
        rs(input, &["PORT"]),
        "  export PORT = 8080 # web\nTOKEN=REDACTED\n"
    );
}

#[test]
fn a_shown_multiline_value_copies_every_line() {
    let input = "A=\"one\r\ntwo\nthree\"\nB=x\n";
    assert_eq!(rs(input, &["A"]), "A=\"one\ntwo\nthree\"\nB=REDACTED\n");
}

#[test]
fn a_repeated_name_follows_the_rule_each_time() {
    let input = "A=1\nB=2\nA=3\n";
    assert_eq!(rs(input, &["A"]), "A=1\nB=REDACTED\nA=3\n");
    assert_eq!(rs(input, &["B"]), "A=REDACTED\nB=2\nA=REDACTED\n");
}

#[test]
fn comments_stay_empty_even_when_a_name_is_shown() {
    assert_eq!(rs("# A=1\nA=2\n", &["A"]), "\nA=2\n");
}

// ---- quotes ----

#[test]
fn quoted_values_spanning_lines_leave_empty_lines() {
    for q in ['"', '\'', '`'] {
        let out = r(&format!("A={q}l1\nl2\nl3{q}\nB=1\n"));
        assert_eq!(out, "A=REDACTED\n\n\nB=REDACTED\n", "{q}");
    }
}

#[test]
fn a_backslash_escapes_only_inside_double_quotes() {
    // \" does not close "
    assert_eq!(r("A=\"x\\\"\nstill\"\nB=1\n"), "A=REDACTED\n\nB=REDACTED\n");
    // \' does close '
    assert_eq!(r("A='x\\'\nB=1\n"), "A=REDACTED\nB=REDACTED\n");
    // and not inside backticks
    assert_eq!(r("A=`x\\`\nB=1\n"), "A=REDACTED\nB=REDACTED\n");
}

#[test]
fn an_escaped_backslash_before_the_quote_lets_it_close() {
    assert_eq!(r("A=\"x\\\\\"\nB=1\n"), "A=REDACTED\nB=REDACTED\n");
}

#[test]
fn text_after_the_closing_quote_belongs_to_the_value() {
    assert_eq!(r("A=\"x\" tail\nB=1\n"), "A=REDACTED\nB=REDACTED\n");
    assert_eq!(r("A=\"x\ny\" \"more\nB=1\n"), "A=REDACTED\n\nB=REDACTED\n");
}

#[test]
fn a_quote_inside_an_unquoted_value_opens_nothing() {
    assert_eq!(r("A=it's\nB=1\n"), "A=REDACTED\nB=REDACTED\n");
}

// ---- line endings ----

#[test]
fn crlf_becomes_lf() {
    assert_eq!(
        r("A=1\r\n\r\n# c\r\nB=2\r\n"),
        "A=REDACTED\n\n\nB=REDACTED\n"
    );
}

#[test]
fn a_trailing_newline_is_kept_and_its_absence_too() {
    assert_eq!(r("A=1\n"), "A=REDACTED\n");
    assert_eq!(r("A=1"), "A=REDACTED");
    assert_eq!(r("A=1\n\n"), "A=REDACTED\n\n");
    assert_eq!(r(""), "");
}

#[test]
fn a_lone_carriage_return_is_not_a_line_ending() {
    // Part of the value, so it stays redacted away.
    assert_eq!(r("A=x\ry\n"), "A=REDACTED\n");
}

// ---- leaks ----

#[test]
fn no_secret_survives_anywhere() {
    let input = "\
# old: SECRET_COMMENT
PLAIN=SECRET_PLAIN
export EXP=SECRET_EXPORT
QUOTED=\"SECRET_Q1
SECRET_Q2 \\\" SECRET_Q3
SECRET_Q4\" SECRET_AFTER
SINGLE='SECRET_S1
SECRET_S2'
TICK=`SECRET_T1
SECRET_T2`
INLINE=SECRET_INLINE # SECRET_TRAILING
   # SECRET_INDENTED
EMPTYQ=\"\" SECRET_AFTER_EMPTY
";
    let out = r(input);
    assert!(!out.contains("SECRET"), "{out}");
    assert_eq!(out.lines().count(), input.lines().count());
    for n in [
        "PLAIN", "EXP", "QUOTED", "SINGLE", "TICK", "INLINE", "EMPTYQ",
    ] {
        assert!(out.contains(&format!("{n}=REDACTED")), "{n}: {out}");
    }
}

// ---- shown_but_absent ----

#[test]
fn shown_names_the_file_never_assigns_are_listed() {
    let input = "A=1\n# B=2\nC=\"x\nD=1\"\n";
    let show = names(&["A", "B", "C", "D", "E"]);
    let absent = shown_but_absent(input.as_bytes(), &show);
    assert_eq!(absent, names(&["B", "D", "E"]));
}

#[test]
fn nothing_is_listed_when_all_are_present_or_none_shown() {
    assert!(shown_but_absent(b"A=1\n", &names(&["A"])).is_empty());
    assert!(shown_but_absent(b"A=1\n", &[]).is_empty());
}

#[test]
fn a_refused_file_lists_nothing() {
    assert!(shown_but_absent(b"junk\n", &names(&["A"])).is_empty());
}
