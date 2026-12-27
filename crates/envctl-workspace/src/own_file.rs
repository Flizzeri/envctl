//! The own-file hook: copies a file `claude` wrote over itself, as `agent`,
//! so `agent` owns it. This module holds the parts that are pure (reading
//! the hook's input and the mounts file, checking a path); the file work is
//! Linux-only.

/// Where the engine layer writes the writable mounts.
pub const WORKSPACE_JSON: &str = "/etc/envctl/workspace.json";

/// The uid of `claude`, the owner of the files the hook acts on.
pub const CLAUDE_UID: u32 = 1001;

/// Why the hook left a file alone.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Left(pub String);

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{copy_over, copy_over_with, handle};

fn left<T>(why: impl Into<String>) -> Result<T, Left> {
    Err(Left(why.into()))
}

/// The path a PostToolUse input names: `tool_input.notebook_path` for
/// NotebookEdit, `tool_input.file_path` for the others.
pub fn hook_path(input: &[u8]) -> Result<String, Left> {
    let doc: serde_json::Value = match serde_json::from_slice(input) {
        Ok(doc) => doc,
        Err(_) => return left("the hook input is not valid JSON"),
    };
    let Some(tool_input) = doc.get("tool_input").and_then(|t| t.as_object()) else {
        return left("the hook input has no tool_input object");
    };
    let key = if doc.get("tool_name").and_then(|n| n.as_str()) == Some("NotebookEdit") {
        "notebook_path"
    } else {
        "file_path"
    };
    match tool_input.get(key).and_then(|p| p.as_str()) {
        Some(path) => Ok(path.to_string()),
        None => left(format!("tool_input.{key} is missing or not a string")),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceFile {
    schema: u32,
    writable: Vec<String>,
}

/// The writable mounts of `/etc/envctl/workspace.json`, read strictly. Any
/// fault, in the file or in one entry, means none are trusted.
pub fn parse_workspace(bytes: &[u8]) -> Result<Vec<String>, Left> {
    let file: WorkspaceFile = match serde_json::from_slice(bytes) {
        Ok(file) => file,
        Err(e) => return left(format!("the workspace file is invalid ({e})")),
    };
    if file.schema != 1 {
        return left(format!(
            "the workspace file has schema {}, not 1",
            file.schema
        ));
    }
    for mount in &file.writable {
        if let Err(Left(why)) = split_path(mount) {
            return left(format!("the workspace file lists {mount:?}: {why}"));
        }
    }
    Ok(file.writable)
}

/// The components of an absolute, normalised path: no empty, `.` or `..`
/// component, no trailing slash, no NUL.
pub fn split_path(path: &str) -> Result<Vec<&str>, Left> {
    if path.contains('\0') {
        return left("path contains a NUL");
    }
    let Some(rest) = path.strip_prefix('/') else {
        return left("path is not absolute");
    };
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|p| matches!(*p, "" | "." | "..")) {
        return left("path is not normalised (an empty, . or .. component, or a trailing slash)");
    }
    Ok(parts)
}

/// The number of components of the closest writable mount that holds the
/// path (given as its components) strictly inside it.
pub fn mount_depth(writable: &[String], parts: &[&str]) -> Option<usize> {
    writable
        .iter()
        .filter_map(|mount| {
            let mount = split_path(mount).ok()?;
            (parts.len() > mount.len() && parts[..mount.len()] == mount[..]).then_some(mount.len())
        })
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(r: Result<impl std::fmt::Debug, Left>) -> String {
        match r {
            Ok(v) => panic!("accepted: {v:?}"),
            Err(Left(why)) => why,
        }
    }

    // ---- hook_path ----

    #[test]
    fn edit_write_and_multiedit_use_file_path() {
        for tool in ["Edit", "Write", "MultiEdit"] {
            let input =
                format!(r#"{{"tool_name":"{tool}","tool_input":{{"file_path":"/work/a"}}}}"#);
            assert_eq!(hook_path(input.as_bytes()).unwrap(), "/work/a", "{tool}");
        }
    }

    #[test]
    fn notebook_edit_uses_notebook_path() {
        let input = br#"{"tool_name":"NotebookEdit","tool_input":{"notebook_path":"/work/n.ipynb","file_path":"/work/other"}}"#;
        assert_eq!(hook_path(input).unwrap(), "/work/n.ipynb");
        let input = br#"{"tool_name":"NotebookEdit","tool_input":{"file_path":"/work/other"}}"#;
        assert!(left(hook_path(input)).contains("notebook_path"));
    }

    #[test]
    fn other_tools_do_not_use_notebook_path() {
        let input = br#"{"tool_name":"Write","tool_input":{"notebook_path":"/work/n"}}"#;
        assert!(left(hook_path(input)).contains("file_path"));
    }

    #[test]
    fn bad_hook_input_is_refused() {
        for input in [
            &b""[..],
            b"nope",
            b"[]",
            b"{}",
            b"null",
            br#"{"tool_name":"Write"}"#,
            br#"{"tool_name":"Write","tool_input":[]}"#,
            br#"{"tool_name":"Write","tool_input":"x"}"#,
            br#"{"tool_name":"Write","tool_input":{}}"#,
            br#"{"tool_name":"Write","tool_input":{"file_path":1}}"#,
            br#"{"tool_name":"Write","tool_input":{"file_path":null}}"#,
            b"\xff",
        ] {
            assert!(hook_path(input).is_err(), "{input:?}");
        }
    }

    // ---- parse_workspace ----

    #[test]
    fn a_valid_file_lists_its_mounts() {
        let w = parse_workspace(br#"{"schema":1,"writable":["/work","/data/vol"]}"#).unwrap();
        assert_eq!(w, ["/work", "/data/vol"]);
        assert!(
            parse_workspace(br#"{"schema":1,"writable":[]}"#)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn an_invalid_file_trusts_nothing() {
        for input in [
            &b""[..],
            b"nope",
            b"[]",
            br#"{"schema":2,"writable":["/work"]}"#,
            br#"{"writable":["/work"]}"#,
            br#"{"schema":1}"#,
            br#"{"schema":1,"writable":["/work"],"extra":1}"#,
            br#"{"schema":1,"writable":"/work"}"#,
            br#"{"schema":1,"writable":[1]}"#,
            br#"{"schema":1,"writable":["work"]}"#,
            br#"{"schema":1,"writable":["/work","relative"]}"#,
            br#"{"schema":1,"writable":["/"]}"#,
            br#"{"schema":1,"writable":[""]}"#,
            br#"{"schema":1,"writable":["/work/"]}"#,
            br#"{"schema":1,"writable":["/work/../etc"]}"#,
            br#"{"schema":1,"writable":["/work/./x"]}"#,
            br#"{"schema":1,"writable":["//work"]}"#,
            br#"{"schema":1,"writable":["/wo\u0000rk"]}"#,
        ] {
            assert!(
                parse_workspace(input).is_err(),
                "{}",
                String::from_utf8_lossy(input)
            );
        }
    }

    // ---- split_path ----

    #[test]
    fn a_normalised_absolute_path_splits() {
        assert_eq!(split_path("/work/a/b.txt").unwrap(), ["work", "a", "b.txt"]);
        assert_eq!(split_path("/a").unwrap(), ["a"]);
        assert_eq!(
            split_path("/.hidden/..x/a.").unwrap(),
            [".hidden", "..x", "a."]
        );
    }

    #[test]
    fn other_paths_are_refused() {
        for path in [
            "",
            "/",
            "work/a",
            "./a",
            "../a",
            "/work/../a",
            "/work/./a",
            "/work//a",
            "//work/a",
            "/work/a/",
            "/work/a/.",
            "/work/a/..",
            "/wo\0rk/a",
            "~/a",
        ] {
            assert!(split_path(path).is_err(), "{path:?}");
        }
    }

    // ---- mount_depth ----

    fn depth(writable: &[&str], path: &str) -> Option<usize> {
        let writable: Vec<String> = writable.iter().map(|s| s.to_string()).collect();
        mount_depth(&writable, &split_path(path).unwrap())
    }

    #[test]
    fn a_path_inside_a_mount_gives_the_mounts_depth() {
        assert_eq!(depth(&["/work"], "/work/a"), Some(1));
        assert_eq!(depth(&["/work"], "/work/a/b/c"), Some(1));
        assert_eq!(depth(&["/srv/data"], "/srv/data/x"), Some(2));
    }

    #[test]
    fn the_closest_mount_wins() {
        assert_eq!(depth(&["/work", "/work/vol"], "/work/vol/a"), Some(2));
        assert_eq!(depth(&["/work/vol", "/work"], "/work/vol/a"), Some(2));
        assert_eq!(depth(&["/work", "/work/vol"], "/work/other/a"), Some(1));
    }

    #[test]
    fn a_path_outside_every_mount_gives_none() {
        assert_eq!(depth(&["/work"], "/work2/a"), None);
        assert_eq!(depth(&["/work"], "/wor/a"), None);
        assert_eq!(depth(&["/work"], "/other/work/a"), None);
        assert_eq!(depth(&[], "/work/a"), None);
    }

    #[test]
    fn the_mount_itself_is_not_inside_itself() {
        assert_eq!(depth(&["/work"], "/work"), None);
        assert_eq!(depth(&["/work/vol"], "/work"), None);
    }
}
