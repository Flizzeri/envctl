//! The MCP gate's decision: a pure function of the hook's input.

/// The most the gate reads.
pub const MAX_INPUT: usize = 1 << 20;

/// The tools envctl allows, each by its full name.
const ALLOWED: [&str; 6] = [
    "mcp__ccd_turn__update_plan",
    "mcp__ccd_turn__wrap_up",
    "mcp__ccd_view__show_pane",
    "mcp__ccd_view__close_pane",
    "mcp__ccd_view__get_layout",
    "mcp__ccd_view__set_transcript_view",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Blocked; the message is one line, for the model.
    Block(String),
}

fn block(why: &str) -> Decision {
    Decision::Block(format!("envctl: {why}; blocked"))
}

/// Decides on the hook's JSON input. Anything it cannot understand is
/// blocked; a name that does not start with `mcp__` is not its business.
pub fn decide(input: &[u8]) -> Decision {
    if input.len() > MAX_INPUT {
        return block(&format!("gate input is larger than {MAX_INPUT} bytes"));
    }
    if input.iter().all(u8::is_ascii_whitespace) {
        return block("gate got empty input");
    }
    let value: serde_json::Value = match serde_json::from_slice(input) {
        Ok(v) => v,
        Err(e) => return block(&format!("gate got invalid JSON ({e})")),
    };
    let Some(name) = value.get("tool_name").and_then(|n| n.as_str()) else {
        return block("gate input has no string tool_name");
    };
    // The prefix is matched without regard to case and leading white space,
    // so `MCP__x` or ` mcp__x` are not waved through as "not an MCP tool"
    // should anything ever treat them as one.
    let is_mcp = name
        .trim_start()
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"mcp__"));
    if ALLOWED.contains(&name) || !is_mcp {
        return Decision::Allow;
    }
    let shown: String = name.chars().take(100).collect();
    block(&format!(
        "{shown:?} is not allowed in this workspace (not on the MCP allow-list)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALLOWED: [&str; 6] = [
        "mcp__ccd_turn__update_plan",
        "mcp__ccd_turn__wrap_up",
        "mcp__ccd_view__show_pane",
        "mcp__ccd_view__close_pane",
        "mcp__ccd_view__get_layout",
        "mcp__ccd_view__set_transcript_view",
    ];

    fn call(name: &str) -> Decision {
        let input = serde_json::json!({"tool_name": name, "tool_input": {}, "hook_event_name": "PreToolUse"});
        decide(input.to_string().as_bytes())
    }

    fn blocked(d: Decision) -> String {
        match d {
            Decision::Block(m) => m,
            Decision::Allow => panic!("allowed"),
        }
    }

    #[test]
    fn every_listed_tool_is_allowed() {
        for name in ALLOWED {
            assert_eq!(call(name), Decision::Allow, "{name}");
        }
    }

    #[test]
    fn nearly_allowed_names_are_blocked() {
        for name in [
            "mcp__ccd_turn__update_plan2",
            "mcp__ccd_turn__",
            "mcp__ccd_turn__update_plan ",
            " mcp__ccd_turn__update_plan",
            "mcp__ccd_view__show_pane ",
            "mcp__ccd_view__show_pane\n",
            "mcp__ccd_view__SHOW_PANE",
            "MCP__ccd_view__show_pane",
            "mcp__CCD_view__show_pane",
            "mcp__ccd_view__show_pane\0",
            "mcp__ccd_view__",
            "mcp__ccd_view__show_panes",
            "mcp__ccd_view__show",
            "mcp__ccd_view",
            "mcp__ccd_view__other_tool",
            "mcp__envctl-canary__ping",
            "mcp__claude_ai_Gmail__send",
            "mcp__",
            "mcp__ccd_turn__update_plan__x",
        ] {
            let decision = call(name);
            assert_ne!(decision, Decision::Allow, "{name:?} was allowed");
            let message = blocked(decision);
            assert!(message.starts_with("envctl: "), "{message}");
            assert!(!message.contains('\n'), "{message:?}");
        }
    }

    #[test]
    fn a_name_that_is_not_mcp_is_not_the_gates_business() {
        for name in [
            "Bash",
            "Edit",
            "Write",
            "NotebookEdit",
            "mcp_x",
            "mcp",
            "",
            "xmcp__a",
        ] {
            assert_eq!(call(name), Decision::Allow, "{name:?}");
        }
    }

    #[test]
    fn unreadable_input_is_blocked() {
        for input in [
            &b""[..],
            b"   \n",
            b"not json",
            b"{",
            b"[]",
            b"[{\"tool_name\":\"Bash\"}]",
            b"\"mcp__ccd_turn__wrap_up\"",
            b"null",
            b"42",
            b"{}",
            b"{\"tool_name\":null}",
            b"{\"tool_name\":42}",
            b"{\"tool_name\":[\"Bash\"]}",
            b"{\"tool_name\":{\"a\":1}}",
            b"{\"Tool_Name\":\"Bash\"}",
            b"{\"tool_name\":\"Bash\"} trailing",
            b"\xff\xfe{\"tool_name\":\"Bash\"}",
        ] {
            let message = blocked(decide(input));
            assert!(message.starts_with("envctl: "), "{input:?}: {message}");
        }
    }

    #[test]
    fn input_over_one_mebibyte_is_blocked() {
        let pad = " ".repeat(1 << 20);
        let big = format!("{{\"tool_name\":\"Bash\"}}{pad}");
        assert!(big.len() > 1 << 20);
        assert!(blocked(decide(big.as_bytes())).contains("larger"));
    }

    #[test]
    fn input_of_exactly_one_mebibyte_is_still_read() {
        let head = "{\"tool_name\":\"Bash\"}";
        let big = format!("{head}{}", " ".repeat((1 << 20) - head.len()));
        assert_eq!(big.len(), 1 << 20);
        assert_eq!(decide(big.as_bytes()), Decision::Allow);
    }

    #[test]
    fn the_message_names_the_tool_on_one_line_and_stays_short() {
        let message = blocked(call("mcp__x__a\nb"));
        assert!(message.contains("mcp__x__a"));
        assert!(!message.contains('\n'));
        let long = format!("mcp__{}", "a".repeat(100_000));
        assert!(blocked(call(&long)).len() < 500);
    }

    #[test]
    fn extra_fields_in_the_hook_input_are_fine() {
        let input = br#"{"session_id":"s","tool_name":"mcp__ccd_turn__wrap_up","tool_input":{"a":[1,2]},"x":null}"#;
        assert_eq!(decide(input), Decision::Allow);
    }
}
