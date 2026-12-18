//! The runner's protocol: pure functions over bytes and values.
//!
//! The client sends a 4-byte big-endian length and then that many bytes of
//! JSON. The runner answers with one line, `EXIT <n>` or `REFUSED <reason>`.
//! The client may send lines `SIG <n>` while the command runs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The largest request body the runner accepts.
pub const MAX_REQUEST: u32 = 1 << 20;

/// The one program that runs as `envctl-hook`.
pub const GATE_PATH: &str = "/usr/local/libexec/envctl-mcp-gate";

/// The client's variables that reach the command.
pub const FROM_CLIENT: [&str; 8] = [
    "TERM",
    "COLORTERM",
    "COLUMNS",
    "LINES",
    "NO_COLOR",
    "FORCE_COLOR",
    "CLAUDECODE",
    "GIT_EDITOR",
];

/// The proxy variables the runner takes from its own environment.
const PROXY: [&str; 6] = [
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "https_proxy",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
];

const BASE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Why a request, a header or a reply was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refusal(pub String);

fn refuse<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(why.into()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
}

/// The request as sent: the length, then the JSON.
pub fn encode_request(request: &Request) -> Result<Vec<u8>, Refusal> {
    let body = match serde_json::to_vec(request) {
        Ok(body) => body,
        Err(e) => return refuse(format!("cannot encode the request ({e})")),
    };
    let len = match u32::try_from(body.len()) {
        Ok(len) if len <= MAX_REQUEST => len,
        _ => {
            return refuse(format!(
                "request too large ({} bytes, at most {MAX_REQUEST})",
                body.len()
            ));
        }
    };
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

pub fn decode_length(header: [u8; 4]) -> Result<u32, Refusal> {
    let len = u32::from_be_bytes(header);
    if len > MAX_REQUEST {
        return refuse(format!(
            "request too large ({len} bytes, at most {MAX_REQUEST})"
        ));
    }
    Ok(len)
}

pub fn parse_request(body: &[u8]) -> Result<Request, Refusal> {
    let value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return refuse(format!("the request is not valid JSON ({e})")),
    };
    let Some(object) = value.as_object() else {
        return refuse("the request is not a JSON object");
    };
    // Specific reasons for the fields that matter, before the generic parse.
    match object.get("argv") {
        None => return refuse("the request has no argv"),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
            if items.is_empty() {
                return refuse("argv is empty: no command given");
            }
        }
        Some(_) => return refuse("argv must be a list of strings"),
    }
    match object.get("cwd") {
        None => return refuse("the request has no cwd"),
        Some(Value::String(_)) => {}
        Some(_) => return refuse("cwd must be a string"),
    }
    match object.get("env") {
        None => return refuse("the request has no env"),
        Some(Value::Object(vars)) if vars.values().all(Value::is_string) => {}
        Some(_) => return refuse("env must be an object of strings"),
    }
    let request: Request = match serde_json::from_value(value) {
        Ok(r) => r,
        Err(e) => return refuse(format!("malformed request ({e})")),
    };
    if request.argv.iter().any(|a| a.contains('\0')) {
        return refuse("argv holds a NUL byte");
    }
    if request.cwd.contains('\0') {
        return refuse("cwd holds a NUL byte");
    }
    if request
        .env
        .iter()
        .any(|(k, v)| k.contains('\0') || v.contains('\0'))
    {
        return refuse("env holds a NUL byte");
    }
    if !request.cwd.starts_with('/') {
        return refuse("cwd must be an absolute path");
    }
    Ok(request)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Exit(i32),
    Refused(String),
}

impl Reply {
    /// The reply as one line, newline included. Newlines in a reason become
    /// spaces, so the reply stays one line.
    pub fn render(&self) -> String {
        match self {
            Reply::Exit(n) => format!("EXIT {n}\n"),
            Reply::Refused(why) => {
                let why: String = why
                    .chars()
                    .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                    .collect();
                format!("REFUSED {why}\n")
            }
        }
    }
}

pub fn parse_reply(line: &str) -> Result<Reply, Refusal> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    if let Some(n) = line.strip_prefix("EXIT ") {
        return match n.parse::<i32>() {
            Ok(n) => Ok(Reply::Exit(n)),
            Err(_) => refuse(format!(
                "the runner's reply has a bad exit status: {line:?}"
            )),
        };
    }
    if let Some(why) = line.strip_prefix("REFUSED ") {
        return Ok(Reply::Refused(why.to_string()));
    }
    refuse(format!(
        "the runner's reply is not EXIT or REFUSED: {line:?}"
    ))
}

/// The signals a client may ask the runner to pass on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Int,
    Term,
    Hup,
}

impl Signal {
    /// The Linux signal number.
    pub fn number(self) -> i32 {
        match self {
            Signal::Hup => 1,
            Signal::Int => 2,
            Signal::Term => 15,
        }
    }
}

/// A control line `SIG <n>`; `None` for anything else, including signals
/// other than INT, TERM and HUP.
pub fn parse_control(line: &str) -> Option<Signal> {
    let mut parts = line.split_whitespace();
    let (Some("SIG"), Some(n), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    if !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match n.parse::<u32>().ok()? {
        1 => Some(Signal::Hup),
        2 => Some(Signal::Int),
        15 => Some(Signal::Term),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    Hook,
    Agent,
}

impl Identity {
    pub fn uid(self) -> u32 {
        match self {
            Identity::Hook => 1003,
            Identity::Agent => 1000,
        }
    }

    pub fn gid(self) -> u32 {
        self.uid()
    }

    /// The user's name.
    pub fn user(self) -> &'static str {
        match self {
            Identity::Hook => "envctl-hook",
            Identity::Agent => "agent",
        }
    }

    fn home(self) -> &'static str {
        match self {
            Identity::Hook => "/",
            Identity::Agent => "/home/agent",
        }
    }
}

/// Only the gate, by its exact path and alone, runs as the hook user.
pub fn runs_as(request: &Request) -> Identity {
    match request.argv.as_slice() {
        [only] if only == GATE_PATH => Identity::Hook,
        _ => Identity::Agent,
    }
}

/// The program and its arguments. An empty `argv` (which `parse_request`
/// refuses) gives an empty program.
pub fn command_line(request: &Request) -> (String, Vec<String>) {
    match request.argv.as_slice() {
        [] => (String::new(), Vec::new()),
        [only] if only == GATE_PATH => (only.clone(), Vec::new()),
        [only] => (
            "/bin/bash".to_string(),
            vec!["-c".to_string(), only.clone()],
        ),
        [program, args @ ..] => (program.clone(), args.to_vec()),
    }
}

/// The command's whole environment: the fixed base, the runner's proxy
/// variables, then the client's allowed names. Nothing else passes.
pub fn environment(
    identity: Identity,
    request_env: &BTreeMap<String, String>,
    runner_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = [
        ("PATH", BASE_PATH),
        ("HOME", identity.home()),
        ("USER", identity.user()),
        ("LOGNAME", identity.user()),
        ("SHELL", "/bin/bash"),
        ("LANG", "C.UTF-8"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    for name in PROXY {
        if let Some(value) = runner_env.get(name) {
            env.insert(name.to_string(), value.clone());
        }
    }
    for name in FROM_CLIENT {
        if let Some(value) = request_env.get(name) {
            env.insert(name.to_string(), value.clone());
        }
    }
    env
}

/// Only `claude` (uid 1001) may use the runner's socket.
pub fn may_connect(peer_uid: u32) -> bool {
    peer_uid == 1001
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOOK: &str = "/usr/local/libexec/envctl-mcp-gate";

    fn req(argv: &[&str]) -> Request {
        Request {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: "/work".into(),
            env: BTreeMap::new(),
        }
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn refusal(body: &str) -> String {
        match parse_request(body.as_bytes()) {
            Ok(r) => panic!("accepted {body}: {r:?}"),
            Err(Refusal(why)) => why,
        }
    }

    // ---- framing ----

    #[test]
    fn encode_is_a_big_endian_length_then_the_json() {
        let mut r = req(&["ls"]);
        r.env.insert("TERM".into(), "xterm".into());
        let bytes = encode_request(&r).unwrap();
        let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        assert_eq!(len, bytes.len() - 4);
        assert_eq!(parse_request(&bytes[4..]).unwrap(), r);
    }

    #[test]
    fn encode_refuses_a_request_over_the_limit() {
        let r = req(&[&"x".repeat(MAX_REQUEST as usize)]);
        assert!(encode_request(&r).is_err());
    }

    #[test]
    fn decode_length_reads_big_endian() {
        assert_eq!(decode_length([0, 0, 1, 2]).unwrap(), 258);
        assert_eq!(decode_length([0, 0, 0, 0]).unwrap(), 0);
    }

    #[test]
    fn decode_length_allows_exactly_one_mebibyte_and_refuses_more() {
        assert_eq!(
            decode_length(MAX_REQUEST.to_be_bytes()).unwrap(),
            MAX_REQUEST
        );
        let err = decode_length((MAX_REQUEST + 1).to_be_bytes()).unwrap_err();
        assert!(err.0.contains("too large"), "{err}");
        assert!(decode_length([0xff; 4]).is_err());
    }

    // ---- parse_request ----

    #[test]
    fn a_complete_request_parses() {
        let r = parse_request(br#"{"argv":["ls","-l"],"cwd":"/work","env":{"TERM":"x"}}"#).unwrap();
        assert_eq!(r.argv, ["ls", "-l"]);
        assert_eq!(r.cwd, "/work");
        assert_eq!(r.env, map(&[("TERM", "x")]));
    }

    #[test]
    fn invalid_json_is_refused() {
        assert!(refusal("{not json").contains("JSON"));
        assert!(refusal("").contains("JSON"));
    }

    #[test]
    fn a_non_object_is_refused() {
        assert!(refusal("[]").contains("object"));
    }

    #[test]
    fn other_fields_are_refused() {
        let why = refusal(r#"{"argv":["a"],"cwd":"/","env":{},"extra":1}"#);
        assert!(why.contains("extra"), "{why}");
    }

    #[test]
    fn missing_fields_are_refused() {
        assert!(refusal(r#"{"argv":["a"],"cwd":"/"}"#).contains("env"));
        assert!(refusal(r#"{"argv":["a"],"env":{}}"#).contains("cwd"));
        assert!(refusal(r#"{"cwd":"/","env":{}}"#).contains("argv"));
    }

    #[test]
    fn an_empty_argv_is_refused() {
        assert!(refusal(r#"{"argv":[],"cwd":"/","env":{}}"#).contains("argv"));
    }

    #[test]
    fn an_argv_that_is_not_a_list_of_strings_is_refused() {
        for argv in [
            r#""ls""#,
            r#"["a",1]"#,
            "null",
            r#"{"a":"b"}"#,
            r#"[["a"]]"#,
        ] {
            let body = format!(r#"{{"argv":{argv},"cwd":"/","env":{{}}}}"#);
            assert!(refusal(&body).contains("argv"), "{argv}");
        }
    }

    #[test]
    fn a_non_string_cwd_or_env_value_is_refused() {
        assert!(refusal(r#"{"argv":["a"],"cwd":1,"env":{}}"#).contains("cwd"));
        assert!(refusal(r#"{"argv":["a"],"cwd":"/","env":{"A":1}}"#).contains("env"));
        assert!(refusal(r#"{"argv":["a"],"cwd":"/","env":[]}"#).contains("env"));
    }

    #[test]
    fn a_nul_anywhere_is_refused() {
        let why = refusal(r#"{"argv":["a\u0000b"],"cwd":"/","env":{}}"#);
        assert!(why.contains("NUL") && why.contains("argv"), "{why}");
        let why = refusal(r#"{"argv":["a"],"cwd":"/w\u0000","env":{}}"#);
        assert!(why.contains("NUL") && why.contains("cwd"), "{why}");
        let why = refusal(r#"{"argv":["a"],"cwd":"/","env":{"A":"b\u0000"}}"#);
        assert!(why.contains("NUL") && why.contains("env"), "{why}");
        let why = refusal(r#"{"argv":["a"],"cwd":"/","env":{"A\u0000":"b"}}"#);
        assert!(why.contains("NUL") && why.contains("env"), "{why}");
    }

    #[test]
    fn a_relative_cwd_is_refused() {
        for cwd in ["work", "", "./work", "~"] {
            let body = format!(r#"{{"argv":["a"],"cwd":"{cwd}","env":{{}}}}"#);
            assert!(refusal(&body).contains("absolute"), "{cwd:?}");
        }
    }

    // ---- replies ----

    #[test]
    fn replies_render_as_one_line() {
        assert_eq!(Reply::Exit(0).render(), "EXIT 0\n");
        assert_eq!(Reply::Exit(137).render(), "EXIT 137\n");
        assert_eq!(Reply::Refused("no".into()).render(), "REFUSED no\n");
    }

    #[test]
    fn a_refusal_reason_never_holds_a_newline() {
        let text = Reply::Refused("a\nb\r\nc".into()).render();
        assert_eq!(text.matches('\n').count(), 1, "{text:?}");
        assert!(text.ends_with('\n'));
        assert!(!text.contains('\r'));
        assert!(text.starts_with("REFUSED a"));
    }

    #[test]
    fn replies_parse_back() {
        assert_eq!(parse_reply("EXIT 3\n").unwrap(), Reply::Exit(3));
        assert_eq!(parse_reply("EXIT 3").unwrap(), Reply::Exit(3));
        assert_eq!(
            parse_reply("REFUSED cwd is not a folder\n").unwrap(),
            Reply::Refused("cwd is not a folder".into())
        );
        let r = Reply::Refused("x y".into());
        assert_eq!(parse_reply(&r.render()).unwrap(), r);
    }

    #[test]
    fn bad_replies_are_refused() {
        for line in [
            "",
            "\n",
            "EXIT",
            "EXIT x\n",
            "EXIT 1 2\n",
            "exit 1\n",
            "OK\n",
            "EXIT 99999999999\n",
        ] {
            assert!(parse_reply(line).is_err(), "{line:?}");
        }
    }

    // ---- control lines ----

    #[test]
    fn only_int_term_and_hup_are_signals() {
        assert_eq!(parse_control("SIG 2"), Some(Signal::Int));
        assert_eq!(parse_control("SIG 15\n"), Some(Signal::Term));
        assert_eq!(parse_control("SIG 1"), Some(Signal::Hup));
        for line in [
            "SIG 9",
            "SIG 0",
            "SIG 3",
            "SIG 17",
            "SIG",
            "SIG INT",
            "SIG -2",
            "SIG +2",
            "SIG 2 3",
            "sig 2",
            "KILL 2",
            "",
            "SIG 99999999999",
        ] {
            assert_eq!(parse_control(line), None, "{line:?}");
        }
    }

    #[test]
    fn signals_have_their_linux_numbers() {
        assert_eq!(Signal::Hup.number(), 1);
        assert_eq!(Signal::Int.number(), 2);
        assert_eq!(Signal::Term.number(), 15);
    }

    // ---- runs_as ----

    #[test]
    fn only_the_exact_gate_path_runs_as_the_hook() {
        assert_eq!(runs_as(&req(&[HOOK])), Identity::Hook);
        for argv in [
            vec![HOOK, "x"],
            vec!["/usr/local/libexec/envctl-mcp-gate "],
            vec!["/usr/local/libexec/envctl-mcp-gate;id"],
            vec!["/usr/local/libexec/../libexec/envctl-mcp-gate"],
            vec!["envctl-mcp-gate"],
            vec!["/usr/local/libexec/envctl-own-file"],
            vec!["/bin/bash", HOOK],
            vec!["ls"],
        ] {
            assert_eq!(runs_as(&req(&argv)), Identity::Agent, "{argv:?}");
        }
    }

    #[test]
    fn identities_have_their_ids() {
        assert_eq!((Identity::Agent.uid(), Identity::Agent.gid()), (1000, 1000));
        assert_eq!((Identity::Hook.uid(), Identity::Hook.gid()), (1003, 1003));
    }

    // ---- command_line ----

    #[test]
    fn one_string_runs_under_bash() {
        assert_eq!(
            command_line(&req(&["echo hi | cat"])),
            (
                "/bin/bash".to_string(),
                vec!["-c".to_string(), "echo hi | cat".to_string()]
            )
        );
    }

    #[test]
    fn several_strings_are_a_program_and_its_arguments() {
        assert_eq!(
            command_line(&req(&["git", "status", "-s"])),
            (
                "git".to_string(),
                vec!["status".to_string(), "-s".to_string()]
            )
        );
    }

    #[test]
    fn the_hook_runs_directly_with_no_bash() {
        assert_eq!(command_line(&req(&[HOOK])), (HOOK.to_string(), Vec::new()));
    }

    // ---- environment ----

    const PROXY: [&str; 6] = [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "https_proxy",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
    ];
    const FROM_CLIENT: [&str; 8] = [
        "TERM",
        "COLORTERM",
        "COLUMNS",
        "LINES",
        "NO_COLOR",
        "FORCE_COLOR",
        "CLAUDECODE",
        "GIT_EDITOR",
    ];

    fn runner_env() -> BTreeMap<String, String> {
        let mut e: BTreeMap<String, String> = PROXY
            .iter()
            .map(|n| (n.to_string(), format!("http://proxy/{n}")))
            .collect();
        e.insert("SECRET".into(), "runner-only".into());
        e.insert("PATH".into(), "/runner/path".into());
        e
    }

    #[test]
    fn the_agent_base_is_fixed() {
        let env = environment(Identity::Agent, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(
            env,
            map(&[
                (
                    "PATH",
                    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
                ),
                ("HOME", "/home/agent"),
                ("USER", "agent"),
                ("LOGNAME", "agent"),
                ("SHELL", "/bin/bash"),
                ("LANG", "C.UTF-8"),
            ])
        );
    }

    #[test]
    fn the_hook_has_its_own_home_and_names() {
        let env = environment(Identity::Hook, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(env["HOME"], "/");
        assert_eq!(env["USER"], "envctl-hook");
        assert_eq!(env["LOGNAME"], "envctl-hook");
        assert_eq!(env["LANG"], "C.UTF-8");
        assert!(env.contains_key("PATH"));
    }

    #[test]
    fn the_six_proxy_variables_come_from_the_runner_and_nothing_else_does() {
        let env = environment(Identity::Agent, &BTreeMap::new(), &runner_env());
        for n in PROXY {
            assert_eq!(env[n], format!("http://proxy/{n}"));
        }
        assert!(!env.contains_key("SECRET"));
        assert_ne!(env["PATH"], "/runner/path");
    }

    #[test]
    fn proxy_variables_in_the_request_do_not_override_the_runners() {
        let req_env = map(&[("HTTPS_PROXY", "http://evil"), ("no_proxy", "*")]);
        let env = environment(Identity::Agent, &req_env, &runner_env());
        assert_eq!(env["HTTPS_PROXY"], "http://proxy/HTTPS_PROXY");
        assert_eq!(env["no_proxy"], "http://proxy/no_proxy");
    }

    #[test]
    fn a_missing_runner_proxy_variable_stays_missing() {
        let env = environment(
            Identity::Agent,
            &map(&[("HTTPS_PROXY", "x")]),
            &BTreeMap::new(),
        );
        assert!(!env.contains_key("HTTPS_PROXY"));
    }

    #[test]
    fn the_eight_client_names_pass() {
        let req_env: BTreeMap<_, _> = FROM_CLIENT
            .iter()
            .map(|n| (n.to_string(), format!("v-{n}")))
            .collect();
        let env = environment(Identity::Agent, &req_env, &BTreeMap::new());
        for n in FROM_CLIENT {
            assert_eq!(env[n], format!("v-{n}"));
        }
    }

    #[test]
    fn nothing_else_from_the_client_passes() {
        let req_env = map(&[
            ("CLAUDE_CODE_OAUTH_TOKEN", "sk-secret"),
            ("CLAUDE_CODE_ENTRYPOINT", "x"),
            ("CLAUDE_CODE_SHELL_PREFIX", "x"),
            ("LD_PRELOAD", "/tmp/evil.so"),
            ("LD_LIBRARY_PATH", "/tmp"),
            ("PATH", "/tmp/evil"),
            ("HOME", "/root"),
            ("USER", "root"),
            ("LOGNAME", "root"),
            ("SHELL", "/tmp/sh"),
            ("LANG", "x"),
            ("BASH_ENV", "/tmp/x"),
            ("term", "lower"),
            ("TERM ", "space"),
            ("TERM", "xterm"),
        ]);
        for identity in [Identity::Agent, Identity::Hook] {
            let env = environment(identity, &req_env, &BTreeMap::new());
            let base = environment(identity, &BTreeMap::new(), &BTreeMap::new());
            let mut expected = base.clone();
            expected.insert("TERM".into(), "xterm".into());
            assert_eq!(env, expected, "{identity:?}");
            for bad in [
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_ENTRYPOINT",
                "LD_PRELOAD",
                "BASH_ENV",
            ] {
                assert!(!env.contains_key(bad), "{bad}");
            }
            assert_eq!(env["PATH"], base["PATH"]);
            assert_eq!(env["HOME"], base["HOME"]);
        }
    }

    // ---- may_connect ----

    #[test]
    fn only_claude_may_connect() {
        assert!(may_connect(1001));
        for uid in [0, 1000, 1002, 1003, 1, u32::MAX] {
            assert!(!may_connect(uid), "{uid}");
        }
    }
}
