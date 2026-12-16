#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_config::{
    Access, ConfigError, ContainerPath, Engine, EnvVarName, Environment, HostPath, Kex, Mount,
    Name, Toolchain, parse,
};
use envctl_egress::Rule;

fn refused(input: &str) -> Vec<ConfigError> {
    parse(input)
        .expect_err("should be refused")
        .errors()
        .to_vec()
}

fn ok(input: &str) -> Environment {
    match parse(input) {
        Ok(e) => e,
        Err(e) => panic!("should be accepted, got:\n{e}"),
    }
}

/// Assert exactly one error, at `path`, whose message contains `needle`.
fn assert_refused(input: &str, path: &str, needle: &str) {
    let errs = refused(input);
    assert_eq!(errs.len(), 1, "input:\n{input}\nerrors: {errs:?}");
    assert_eq!(errs[0].path(), path, "{}", errs[0]);
    assert!(
        errs[0].message().contains(needle),
        "message {:?} does not contain {needle:?}",
        errs[0].message()
    );
}

fn top(rest: &str) -> String {
    format!("envctl = 1\nname = \"x\"\n{rest}\n")
}

fn mounts(items: &str) -> String {
    top(&format!("mounts = [\n{items}\n]"))
}

// ---- accepted ----

const SPEC_EXAMPLE: &str = r#"
envctl = 1
name = "myproject"
engine = "podman"
toolchains = ["node@22"]

mounts = [
  { host = "~/code/myproject", at = "/work", mode = "rw" },
  { at = "/work/secrets", mode = "hidden" },
  { at = "/work/.env", mode = "redacted", show = ["PORT"] },
  { at = "/home/agent/.cache", mode = "volume" },
]

[network]
allow = ["api.anthropic.com", "registry.npmjs.org"]

[ssh]
kex = "pq-only"
"#;

#[test]
fn spec_example_parses_to_the_expected_value() {
    let env = ok(SPEC_EXAMPLE);
    let cp = |s| ContainerPath::new(s).unwrap();
    assert_eq!(env.schema_version, 1);
    assert_eq!(env.name, Name::new("myproject").unwrap());
    assert_eq!(env.engine, Engine::Podman);
    assert_eq!(env.toolchains, vec![Toolchain::new("node@22").unwrap()]);
    assert_eq!(env.toolchains[0].name(), "node");
    assert_eq!(env.toolchains[0].version(), "22");
    assert_eq!(
        env.mounts,
        vec![
            Mount::Bind {
                host: HostPath::new("~/code/myproject").unwrap(),
                at: cp("/work"),
                access: Access::ReadWrite,
                sensitive: false,
            },
            Mount::Hidden {
                at: cp("/work/secrets")
            },
            Mount::Redacted {
                at: cp("/work/.env"),
                show: vec![EnvVarName::new("PORT").unwrap()],
            },
            Mount::Volume {
                at: cp("/home/agent/.cache")
            },
        ]
    );
    assert_eq!(
        env.network.allow,
        vec![
            Rule::parse("api.anthropic.com").unwrap(),
            Rule::parse("registry.npmjs.org").unwrap()
        ]
    );
    assert_eq!(env.ssh.kex, Kex::PqOnly);
}

#[test]
fn minimal_file_gets_all_defaults() {
    let env = ok("envctl = 1\nname = \"x\"\n");
    assert_eq!(env.schema_version, 1);
    assert_eq!(env.name.as_str(), "x");
    assert_eq!(env.engine, Engine::Podman);
    assert_eq!(env.ssh.kex, Kex::PqOnly);
    assert!(env.toolchains.is_empty());
    assert!(env.mounts.is_empty());
    assert!(env.network.allow.is_empty());
}

#[test]
fn docker_and_pq_preferred_are_accepted() {
    let env = ok(&top("engine = \"docker\"\n[ssh]\nkex = \"pq-preferred\""));
    assert_eq!(env.engine, Engine::Docker);
    assert_eq!(env.ssh.kex, Kex::PqPreferred);
}

#[test]
fn tilde_hosts_are_accepted_as_written() {
    for host in ["~", "~/code", "/abs/path"] {
        let env = ok(&mounts(&format!(
            r#"{{ host = "{host}", at = "/w", mode = "ro" }}"#
        )));
        match &env.mounts[0] {
            Mount::Bind {
                host: h, access, ..
            } => {
                assert_eq!(h.as_str(), host);
                assert_eq!(*access, Access::ReadOnly);
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn dots_inside_container_path_names_are_fine() {
    for at in ["/work/.env", "/a/..b", "/a/b.", "/.hidden/x"] {
        ok(&mounts(&format!(r#"{{ at = "{at}", mode = "volume" }}"#)));
    }
}

#[test]
fn sensitive_is_accepted_on_rw_and_ro() {
    for mode in ["rw", "ro"] {
        let env = ok(&mounts(&format!(
            r#"{{ host = "~/.ssh", at = "/s", mode = "{mode}", sensitive = true }}"#
        )));
        assert!(matches!(
            env.mounts[0],
            Mount::Bind {
                sensitive: true,
                ..
            }
        ));
    }
}

#[test]
fn redacted_without_show_has_empty_show() {
    let env = ok(&mounts(r#"{ at = "/e", mode = "redacted" }"#));
    assert!(matches!(&env.mounts[0], Mount::Redacted { show, .. } if show.is_empty()));
}

// ---- unknown keys ----

#[test]
fn unknown_keys_are_refused_everywhere() {
    for input in [
        top("bogus = 1"),
        top("[network]\nbogus = 1"),
        top("[ssh]\nbogus = 1"),
        mounts(r#"{ at = "/a", mode = "volume", bogus = 1 }"#),
    ] {
        let errs = refused(&input);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].path(), "document");
        assert!(errs[0].message().contains("bogus"), "{}", errs[0]);
        assert!(errs[0].position().is_some());
    }
}

// ---- name ----

#[test]
fn bad_names_are_refused() {
    let long = "a".repeat(33);
    let cases: Vec<(String, &str)> = vec![
        ("".into(), "1 to 32"),
        ("Abc".into(), "lowercase"),
        ("1abc".into(), "start with a letter"),
        ("-abc".into(), "start with a letter"),
        ("abc-".into(), "end with"),
        ("a--b".into(), "--"),
        (long, "32"),
        ("caf\u{e9}".into(), "ASCII"),
        ("a_b".into(), "lowercase"),
        ("a.b".into(), "lowercase"),
    ];
    for (name, needle) in cases {
        let input = format!("envctl = 1\nname = \"{name}\"\n");
        let errs = refused(&input);
        assert_eq!(errs.len(), 1, "{name:?}: {errs:?}");
        assert_eq!(errs[0].path(), "name", "{name:?}");
        assert!(errs[0].message().contains(needle), "{name:?}: {}", errs[0]);
        assert!(errs[0].position().is_some());
    }
}

#[test]
fn missing_name_is_refused() {
    let errs = refused("envctl = 1\n");
    assert_eq!(errs.len(), 1);
    assert_eq!(errs[0].path(), "name");
    assert!(errs[0].message().contains("required"));
}

#[test]
fn name_of_32_chars_is_accepted() {
    ok(&format!("envctl = 1\nname = \"{}\"\n", "a".repeat(32)));
    ok("envctl = 1\nname = \"a-b-1\"\n");
}

#[test]
fn unknown_engine_is_refused() {
    assert_refused(&top("engine = \"lxc\""), "engine", "podman");
}

// ---- mounts: mode and key combinations ----

#[test]
fn missing_mode_is_refused() {
    assert_refused(
        &mounts(r#"{ at = "/a", host = "/h" }"#),
        "mounts[0].mode",
        "required",
    );
}

#[test]
fn unknown_mode_is_refused() {
    assert_refused(
        &mounts(r#"{ at = "/a", mode = "rwx" }"#),
        "mounts[0].mode",
        "rw",
    );
}

#[test]
fn missing_at_is_refused() {
    assert_refused(
        &mounts(r#"{ mode = "volume" }"#),
        "mounts[0].at",
        "required",
    );
}

#[test]
fn host_is_refused_on_volume_hidden_redacted() {
    for mode in ["volume", "hidden", "redacted"] {
        assert_refused(
            &mounts(&format!(r#"{{ at = "/a", mode = "{mode}", host = "/h" }}"#)),
            "mounts[0].host",
            mode,
        );
    }
}

#[test]
fn host_is_required_on_rw_and_ro() {
    for mode in ["rw", "ro"] {
        assert_refused(
            &mounts(&format!(r#"{{ at = "/a", mode = "{mode}" }}"#)),
            "mounts[0].host",
            "required",
        );
    }
}

#[test]
fn show_is_refused_on_rw_ro_volume_hidden() {
    for mode in ["rw", "ro", "volume", "hidden"] {
        let host = if mode == "rw" || mode == "ro" {
            r#"host = "/h","#
        } else {
            ""
        };
        assert_refused(
            &mounts(&format!(
                r#"{{ {host} at = "/a", mode = "{mode}", show = ["A"] }}"#
            )),
            "mounts[0].show",
            mode,
        );
    }
}

#[test]
fn sensitive_is_refused_on_volume_hidden_redacted() {
    for mode in ["volume", "hidden", "redacted"] {
        assert_refused(
            &mounts(&format!(
                r#"{{ at = "/a", mode = "{mode}", sensitive = false }}"#
            )),
            "mounts[0].sensitive",
            mode,
        );
    }
}

// ---- at ----

#[test]
fn bad_container_paths_are_refused() {
    let cases = [
        ("work", "absolute"),
        ("/", "root"),
        ("/a//b", "empty"),
        ("/a/./b", "`.`"),
        ("/a/../b", "`..`"),
        ("/a/.", "`.`"),
        ("/a/..", "`..`"),
        ("/a/", "trailing"),
        ("/a\\nb", "control"),
        ("/a\\u0000b", "control"),
    ];
    for (at, needle) in cases {
        let errs = refused(&mounts(&format!(r#"{{ at = "{at}", mode = "volume" }}"#)));
        assert_eq!(errs.len(), 1, "{at:?}: {errs:?}");
        assert_eq!(errs[0].path(), "mounts[0].at", "{at:?}");
        assert!(errs[0].message().contains(needle), "{at:?}: {}", errs[0]);
        assert!(errs[0].position().is_some());
    }
}

#[test]
fn duplicate_at_is_refused_on_the_second_mount() {
    let errs = refused(&mounts(
        r#"{ at = "/a", mode = "volume" },
{ at = "/b", mode = "volume" },
{ at = "/a", mode = "hidden" }"#,
    ));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].path(), "mounts[2].at");
    assert!(errs[0].message().contains("mounts[0]"), "{}", errs[0]);
}

// ---- host ----

#[test]
fn bad_host_paths_are_refused() {
    let cases = [
        ("code/x", "absolute"),
        ("./x", "absolute"),
        ("~user/x", "~user"),
        ("", "empty"),
        ("/a\\nb", "control"),
    ];
    for (host, needle) in cases {
        let errs = refused(&mounts(&format!(
            r#"{{ host = "{host}", at = "/a", mode = "rw" }}"#
        )));
        assert_eq!(errs.len(), 1, "{host:?}: {errs:?}");
        assert_eq!(errs[0].path(), "mounts[0].host", "{host:?}");
        assert!(errs[0].message().contains(needle), "{host:?}: {}", errs[0]);
    }
}

// ---- show ----

#[test]
fn bad_show_entries_are_refused_with_their_index() {
    for (bad, needle) in [("1X", "letter"), ("A-B", "letters, digits"), ("", "empty")] {
        assert_refused(
            &mounts(&format!(
                r#"{{ at = "/e", mode = "redacted", show = ["OK", "{bad}"] }}"#
            )),
            "mounts[0].show[1]",
            needle,
        );
    }
}

#[test]
fn duplicate_show_entry_is_refused() {
    assert_refused(
        &mounts(r#"{ at = "/e", mode = "redacted", show = ["A", "B", "A"] }"#),
        "mounts[0].show[2]",
        "duplicate",
    );
}

// ---- toolchains ----

#[test]
fn bad_toolchains_are_refused() {
    let cases = [
        ("node", "exactly one `@`"),
        ("a@b@c", "exactly one `@`"),
        ("@22", "name"),
        ("node@", "version"),
        ("Node@22", "name"),
        ("1node@22", "name"),
        ("no_de@22", "name"),
        ("node@2 2", "version"),
        ("node@2/2", "version"),
    ];
    for (tc, needle) in cases {
        assert_refused(
            &top(&format!(r#"toolchains = ["ok@1", "{tc}"]"#)),
            "toolchains[1]",
            needle,
        );
    }
}

#[test]
fn toolchain_versions_allow_dot_dash_underscore() {
    ok(&top(r#"toolchains = ["node@22.1.0-rc_1", "python@3"]"#));
}

#[test]
fn same_toolchain_name_twice_is_refused() {
    assert_refused(
        &top(r#"toolchains = ["node@22", "node@20"]"#),
        "toolchains[1]",
        "more than once",
    );
}

// ---- network and ssh ----

#[test]
fn bad_allow_entries_are_refused() {
    for (bad, needle) in [
        ("", "empty"),
        ("a b", "not allowed"),
        (" a", "not allowed"),
        ("a\\tb", "not allowed"),
    ] {
        assert_refused(
            &top(&format!("[network]\nallow = [\"ok.com\", \"{bad}\"]")),
            "network.allow[1]",
            needle,
        );
    }
}

#[test]
fn duplicate_allow_entry_is_refused() {
    assert_refused(
        &top("[network]\nallow = [\"a.com\", \"b.com\", \"a.com\"]"),
        "network.allow[2]",
        "duplicate",
    );
}

#[test]
fn classic_kex_is_refused() {
    assert_refused(&top("[ssh]\nkex = \"classic\""), "ssh.kex", "pq-only");
}

// ---- limits ----

fn volume_mounts(n: usize) -> String {
    (0..n)
        .map(|i| format!(r#"{{ at = "/m{i}", mode = "volume" }}"#))
        .collect::<Vec<_>>()
        .join(",\n")
}

#[test]
fn mount_limit_is_256() {
    assert_eq!(ok(&mounts(&volume_mounts(256))).mounts.len(), 256);
    assert_refused(&mounts(&volume_mounts(257)), "mounts", "256");
}

#[test]
fn toolchain_limit_is_64() {
    // Distinct names need distinct letters-only strings.
    let names = |n: usize| {
        (0..n)
            .map(|i| {
                format!(
                    "\"{}{}@1\"",
                    char::from(b'a' + (i / 26) as u8),
                    char::from(b'a' + (i % 26) as u8)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    assert_eq!(
        ok(&top(&format!("toolchains = [{}]", names(64))))
            .toolchains
            .len(),
        64
    );
    assert_refused(
        &top(&format!("toolchains = [{}]", names(65))),
        "toolchains",
        "64",
    );
}

#[test]
fn allow_limit_is_1024() {
    let list = |n: usize| {
        (0..n)
            .map(|i| format!("\"h{i}.example\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    assert_eq!(
        ok(&top(&format!("[network]\nallow = [{}]", list(1024))))
            .network
            .allow
            .len(),
        1024
    );
    assert_refused(
        &top(&format!("[network]\nallow = [{}]", list(1025))),
        "network.allow",
        "1024",
    );
}

// ---- collecting errors ----

#[test]
fn several_errors_are_all_reported() {
    let input = r#"
envctl = 1
name = "Bad"
toolchains = ["node"]
mounts = [
  { at = "rel", mode = "volume" },
  { at = "/ok", mode = "rw" },
]
"#;
    let errs = refused(input);
    let paths: Vec<_> = errs.iter().map(|e| e.path()).collect();
    assert_eq!(
        paths,
        ["name", "toolchains[0]", "mounts[0].at", "mounts[1].host"],
        "{errs:?}"
    );
}

#[test]
fn limit_error_does_not_hide_other_sections() {
    let input = format!(
        "envctl = 1\nname = \"Bad\"\nmounts = [\n{}\n]\n",
        volume_mounts(257)
    );
    let errs = refused(&input);
    let paths: Vec<_> = errs.iter().map(|e| e.path()).collect();
    assert_eq!(paths, ["name", "mounts"], "{errs:?}");
}

// ---- rendering ----

#[test]
fn errors_render_with_path_position_and_rule() {
    let errs = parse("envctl = 1\nname = \"Bad\"\n").unwrap_err();
    let text = errs.to_string();
    assert!(text.starts_with("name (line 2, column 8): "), "{text}");
    assert!(text.contains("`Bad`"), "{text}");
}

#[test]
fn long_or_control_values_are_not_quoted() {
    let errs = parse(&mounts(r#"{ at = "/a\nb", mode = "volume" }"#)).unwrap_err();
    assert!(!errs.to_string().contains("/a\nb"));
    let long = "A".repeat(100);
    let errs = parse(&format!("envctl = 1\nname = \"{long}\"\n")).unwrap_err();
    assert!(!errs.to_string().contains(&long));
}
