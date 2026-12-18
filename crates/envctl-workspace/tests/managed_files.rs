//! The files baked into the workspace image stay in step with the programs.
//! They are read from the repository, so these run everywhere.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use envctl_workspace::protocol::GATE_PATH;
use serde_json::{Value, json};

const CLIENT_PATH: &str = "/usr/local/bin/envctl-run";
const OWN_FILE_PATH: &str = "/usr/local/libexec/envctl-own-file";

fn repo_file(relative: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{} is not JSON: {e}", path.display()))
}

fn settings() -> Value {
    repo_file("images/workspace/managed-settings.json")
}

/// The one hook of `event`: its matcher and its command.
fn hook(settings: &Value, event: &str) -> (String, String) {
    let groups = settings["hooks"][event].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{event} has exactly one matcher group");
    let hooks = groups[0]["hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), 1, "{event} has exactly one hook");
    assert_eq!(hooks[0]["type"], "command");
    (
        groups[0]["matcher"].as_str().unwrap().to_string(),
        hooks[0]["command"].as_str().unwrap().to_string(),
    )
}

fn matcher_names(matcher: &str) -> Vec<&str> {
    matcher.split('|').collect()
}

#[test]
fn the_pre_tool_use_hook_is_the_gate_on_every_mcp_tool() {
    let (matcher, command) = hook(&settings(), "PreToolUse");
    assert_eq!(command, GATE_PATH);
    assert!(matcher_names(&matcher).contains(&"mcp__.*"), "{matcher}");
}

#[test]
fn the_post_tool_use_hook_is_own_file_on_the_four_editing_tools() {
    let (matcher, command) = hook(&settings(), "PostToolUse");
    assert_eq!(command, OWN_FILE_PATH);
    let names = matcher_names(&matcher);
    for tool in ["Edit", "MultiEdit", "Write", "NotebookEdit"] {
        assert!(names.contains(&tool), "{tool} is missing from {matcher}");
    }
}

#[test]
fn only_these_two_hook_events_exist() {
    let s = settings();
    let events: Vec<&String> = s["hooks"].as_object().unwrap().keys().collect();
    assert_eq!(events, ["PostToolUse", "PreToolUse"]);
}

#[test]
fn the_shell_prefix_is_the_client() {
    assert_eq!(settings()["env"]["CLAUDE_CODE_SHELL_PREFIX"], CLIENT_PATH);
}

#[test]
fn no_mcp_server_is_allowed() {
    assert_eq!(settings()["allowedMcpServers"], json!([]));
}

#[test]
fn the_three_switches_are_set() {
    let s = settings();
    assert_eq!(s["permissions"]["disableBypassPermissionsMode"], "disable");
    assert_eq!(s["allowManagedHooksOnly"], true);
    assert_eq!(s["allowManagedMcpServersOnly"], true);
}

#[test]
fn project_mcp_servers_are_not_switched_on() {
    // The spike set this to prove the managed-only lock held against a
    // project server. With no allowed server it has no job, and a managed
    // setting that approves project servers is a risk.
    assert!(settings().get("enableAllProjectMcpServers").is_none());
}

#[test]
fn every_deny_entry_of_the_spike_is_kept() {
    let spike = repo_file("spike/managed/managed-settings.json");
    let spike_deny = spike["permissions"]["deny"].as_array().unwrap();
    assert!(!spike_deny.is_empty());
    let s = settings();
    let deny = s["permissions"]["deny"].as_array().unwrap();
    for entry in spike_deny {
        assert!(deny.contains(entry), "the deny entry {entry} was dropped");
    }
}

#[test]
fn no_deny_entry_covers_a_tool_the_gate_allows() {
    let s = settings();
    for entry in s["permissions"]["deny"].as_array().unwrap() {
        let entry = entry.as_str().unwrap();
        assert!(
            !entry.starts_with("mcp__ccd_turn") && !entry.starts_with("mcp__ccd_view"),
            "{entry} would deny a tool the gate allows"
        );
    }
}

#[test]
fn managed_mcp_has_no_servers() {
    assert_eq!(
        repo_file("images/workspace/managed-mcp.json"),
        json!({"mcpServers": {}})
    );
}
