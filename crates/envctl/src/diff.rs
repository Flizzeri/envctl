//! Comparing the desired environment with what was last applied, and
//! sorting every difference by what it costs. See "Changes and their cost"
//! in `docs/architecture.md`.

use crate::desired::{AccessName, DMount, Desired, KexName};
use serde::Serialize;

/// What a change costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Cost {
    /// There is no applied environment: all of it is new.
    Create,
    /// No interruption.
    Live,
    /// The workspace is recreated.
    Restart,
    /// The image is rebuilt.
    Rebuild,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub cost: Cost,
    pub kind: &'static str,
    /// The container path or host path the change is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// Every difference between `applied` and `desired`; empty when there is
/// none. Without an applied record, one `create_environment` change.
pub fn changes(applied: Option<&Desired>, desired: &Desired) -> Vec<Change> {
    let Some(have) = applied else {
        return vec![change(Cost::Create, "create_environment", None, None, None)];
    };
    let mut out = Vec::new();

    // Live: the allow-list and the SSH entry.
    let (have_allow, want_allow) = (&have.proxy.allow, &desired.proxy.allow);
    for rule in have_allow.iter().filter(|r| !want_allow.contains(r)) {
        out.push(change(Cost::Live, "allow_removed", None, Some(rule), None));
    }
    for rule in want_allow.iter().filter(|r| !have_allow.contains(r)) {
        out.push(change(Cost::Live, "allow_added", None, None, Some(rule)));
    }
    if have_allow != want_allow && out.is_empty() {
        out.push(change(Cost::Live, "allow_reordered", None, None, None));
    }
    if have.ssh.alias != desired.ssh.alias {
        out.push(change(
            Cost::Live,
            "ssh_changed",
            None,
            Some(&have.ssh.alias),
            Some(&desired.ssh.alias),
        ));
    }

    // Restart: the kex setting, which the workspace's own sshd enforces and
    // so has to reach it (`sshd.conf` is written before the workspace starts).
    if have.ssh.kex != desired.ssh.kex {
        out.push(change(
            Cost::Restart,
            "ssh_kex_changed",
            None,
            Some(kex_text(have.ssh.kex)),
            Some(kex_text(desired.ssh.kex)),
        ));
    }

    // Restart: mounts, compared by where they appear in the container, and
    // the mount points to create.
    let before = out.len();
    let (have_mounts, want_mounts) = (&have.workspace.mounts, &desired.workspace.mounts);
    for old in have_mounts {
        match want_mounts.iter().find(|m| m.at() == old.at()) {
            None => out.push(change(
                Cost::Restart,
                "mount_removed",
                Some(old.at()),
                Some(&describe(old)),
                None,
            )),
            Some(new) if new != old => out.push(change(
                Cost::Restart,
                "mount_changed",
                Some(old.at()),
                Some(&describe(old)),
                Some(&describe(new)),
            )),
            Some(_) => {}
        }
    }
    for new in want_mounts {
        if !have_mounts.iter().any(|m| m.at() == new.at()) {
            out.push(change(
                Cost::Restart,
                "mount_added",
                Some(new.at()),
                None,
                Some(&describe(new)),
            ));
        }
    }
    if have_mounts != want_mounts && out.len() == before {
        out.push(change(Cost::Restart, "mounts_reordered", None, None, None));
    }

    // Mount points `apply` still has to create are work to do, not state to
    // compare: the change goes away once they exist.
    for missing in &desired.to_create {
        out.push(change(
            Cost::Restart,
            "mount_point_missing",
            Some(&missing.path),
            None,
            None,
        ));
    }

    // Rebuild: the image.
    if have.workspace.image != desired.workspace.image {
        out.push(change(
            Cost::Rebuild,
            "image_changed",
            None,
            Some(&have.workspace.image),
            Some(&desired.workspace.image),
        ));
    }
    out
}

/// One live change for each host folder `apply` will make group-writable.
/// Like the mount points to create, they are work to do, so they are not
/// compared with the record.
pub fn group_write_changes(desired: &Desired) -> Vec<Change> {
    desired
        .group_write
        .iter()
        .map(|g| change(Cost::Live, "group_write", Some(&g.at), None, Some(&g.path)))
        .collect()
}

fn kex_text(kex: KexName) -> &'static str {
    match kex {
        KexName::PqOnly => "pq-only",
        KexName::PqPreferred => "pq-preferred",
    }
}

fn change(
    cost: Cost,
    kind: &'static str,
    at: Option<&str>,
    before: Option<&str>,
    after: Option<&str>,
) -> Change {
    Change {
        cost,
        kind,
        at: at.map(Into::into),
        before: before.map(Into::into),
        after: after.map(Into::into),
    }
}

/// A mount in one line, with every path it involves.
pub fn describe(m: &DMount) -> String {
    match m {
        DMount::Bind {
            access,
            host,
            resolved,
            kind,
            sensitive,
            ..
        } => {
            let access = match access {
                AccessName::Ro => "ro",
                AccessName::Rw => "rw",
            };
            let sensitive = if *sensitive { ", sensitive" } else { "" };
            let kind = kind.word();
            format!("bind {access} {host} (resolved {resolved}, {kind}{sensitive})")
        }
        DMount::Volume { .. } => "volume".into(),
        DMount::Hidden { host, .. } => format!("hidden (covers {host})"),
        DMount::Redacted { host, show, .. } => {
            format!("redacted (covers {host}, shows {})", show.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desired::*;

    /// The sample with no mount points to create: those have tests of their own.
    fn sample() -> Desired {
        let mut d = crate::testutil::sample();
        d.to_create.clear();
        d
    }

    fn kinds(cs: &[Change]) -> Vec<(Cost, &'static str)> {
        cs.iter().map(|c| (c.cost, c.kind)).collect()
    }

    #[test]
    fn no_record_means_the_environment_is_created() {
        let cs = changes(None, &sample());
        assert_eq!(kinds(&cs), [(Cost::Create, "create_environment")]);
    }

    #[test]
    fn an_identical_record_means_nothing_to_change() {
        assert!(changes(Some(&sample()), &sample()).is_empty());
    }

    #[test]
    fn the_volume_numbers_of_a_record_are_not_a_change() {
        let mut have = sample();
        have.volumes = Some(
            [
                ("/home/agent/.cache".to_owned(), 1),
                ("/gone".to_owned(), 2),
            ]
            .into(),
        );
        assert!(changes(Some(&have), &sample()).is_empty());
    }

    #[test]
    fn a_folder_to_make_group_writable_is_one_live_change_at_its_mount() {
        assert!(group_write_changes(&sample()).is_empty());
        let mut d = sample();
        d.group_write = vec![GroupWrite {
            at: "/work".into(),
            path: "/home/a/code".into(),
        }];
        let cs = group_write_changes(&d);
        assert_eq!(kinds(&cs), [(Cost::Live, "group_write")]);
        assert_eq!(cs[0].at.as_deref(), Some("/work"));
        assert_eq!(cs[0].after.as_deref(), Some("/home/a/code"));
        // It is work to do, not state: the record is not compared on it.
        assert!(changes(Some(&d), &sample()).is_empty());
        assert!(changes(Some(&sample()), &d).is_empty());
    }

    #[test]
    fn allow_rules_added_and_removed_are_live() {
        let mut want = sample();
        want.proxy.allow = vec!["registry.npmjs.org".into(), "example.com".into()];
        let cs = changes(Some(&sample()), &want);
        assert_eq!(kinds(&cs), [(Cost::Live, "allow_added")]);
        assert_eq!(cs[0].after.as_deref(), Some("example.com"));

        let mut want = sample();
        want.proxy.allow = vec![];
        let cs = changes(Some(&sample()), &want);
        assert_eq!(kinds(&cs), [(Cost::Live, "allow_removed")]);
        assert_eq!(cs[0].before.as_deref(), Some("registry.npmjs.org"));
    }

    #[test]
    fn reordered_rules_are_a_live_change() {
        let mut have = sample();
        have.proxy.allow = vec!["a.com".into(), "b.com".into()];
        let mut want = sample();
        want.proxy.allow = vec!["b.com".into(), "a.com".into()];
        assert_eq!(
            kinds(&changes(Some(&have), &want)),
            [(Cost::Live, "allow_reordered")]
        );
    }

    #[test]
    fn mounts_added_removed_and_changed_are_restart() {
        let mut want = sample();
        want.workspace.mounts.push(DMount::Volume {
            at: "/home/agent/new".into(),
        });
        let cs = changes(Some(&sample()), &want);
        assert_eq!(kinds(&cs), [(Cost::Restart, "mount_added")]);
        assert_eq!(cs[0].at.as_deref(), Some("/home/agent/new"));

        let mut want = sample();
        want.workspace.mounts.pop();
        let cs = changes(Some(&sample()), &want);
        assert_eq!(kinds(&cs), [(Cost::Restart, "mount_removed")]);
        assert_eq!(cs[0].at.as_deref(), Some("/home/agent/.cache"));

        let mut want = sample();
        if let DMount::Bind { access, .. } = &mut want.workspace.mounts[0] {
            *access = AccessName::Ro;
        }
        let cs = changes(Some(&sample()), &want);
        assert_eq!(kinds(&cs), [(Cost::Restart, "mount_changed")]);
        assert_eq!(cs[0].at.as_deref(), Some("/work"));
    }

    #[test]
    fn a_moved_resolved_path_shows_both_paths() {
        let mut want = sample();
        if let DMount::Bind { resolved, .. } = &mut want.workspace.mounts[0] {
            *resolved = "/elsewhere/code".into();
        }
        let cs = changes(Some(&sample()), &want);
        assert_eq!(kinds(&cs), [(Cost::Restart, "mount_changed")]);
        assert!(cs[0].before.as_deref().unwrap().contains("/home/a/code"));
        assert!(cs[0].after.as_deref().unwrap().contains("/elsewhere/code"));
    }

    #[test]
    fn reordered_mounts_are_a_restart() {
        let mut want = sample();
        want.workspace.mounts.reverse();
        assert_eq!(
            kinds(&changes(Some(&sample()), &want)),
            [(Cost::Restart, "mounts_reordered")]
        );
    }

    #[test]
    fn mount_points_listed_in_the_record_but_not_wanted_are_no_change() {
        let mut want = crate::testutil::sample();
        want.to_create.clear();
        assert!(changes(Some(&crate::testutil::sample()), &want).is_empty());
    }

    #[test]
    fn a_missing_mount_point_is_a_restart_change_whatever_the_record_holds() {
        // The record lists it too: it is still missing, so still work to do.
        let t = crate::testutil::sample();
        let cs = changes(Some(&t), &t);
        assert_eq!(kinds(&cs), [(Cost::Restart, "mount_point_missing")]);
        assert_eq!(cs[0].at.as_deref(), Some("/home/a/code/node_modules"));
        let mut have = crate::testutil::sample();
        have.to_create.clear();
        let cs = changes(Some(&have), &crate::testutil::sample());
        assert_eq!(kinds(&cs), [(Cost::Restart, "mount_point_missing")]);
    }

    #[test]
    fn with_no_record_the_mount_points_do_not_add_changes() {
        assert_eq!(
            kinds(&changes(None, &crate::testutil::sample())),
            [(Cost::Create, "create_environment")]
        );
    }

    #[test]
    fn the_image_is_a_rebuild_and_ssh_is_live() {
        let mut want = sample();
        want.workspace.image = "localhost/envctl-workspace:next".into();
        let cs = changes(Some(&sample()), &want);
        assert_eq!(kinds(&cs), [(Cost::Rebuild, "image_changed")]);
        assert_eq!(
            cs[0].before.as_deref(),
            Some("localhost/envctl-workspace:dev")
        );
        let mut want = sample();
        want.ssh.alias = "envctl-other".into();
        assert_eq!(
            kinds(&changes(Some(&sample()), &want)),
            [(Cost::Live, "ssh_changed")]
        );
    }

    #[test]
    fn a_different_kex_is_a_restart_because_the_workspaces_sshd_enforces_it() {
        let mut want = sample();
        want.ssh.kex = KexName::PqPreferred;
        let cs = changes(Some(&sample()), &want);
        assert_eq!(kinds(&cs), [(Cost::Restart, "ssh_kex_changed")]);
        assert_eq!(cs[0].before.as_deref(), Some("pq-only"));
        assert_eq!(cs[0].after.as_deref(), Some("pq-preferred"));
        // Both at once: the alias stays a live change of its own.
        want.ssh.alias = "envctl-other".into();
        assert_eq!(
            kinds(&changes(Some(&sample()), &want)),
            [
                (Cost::Live, "ssh_changed"),
                (Cost::Restart, "ssh_kex_changed")
            ]
        );
    }

    #[test]
    fn several_costs_at_once_come_out_live_then_restart_then_rebuild() {
        let mut want = sample();
        want.workspace.image = "x".into();
        want.workspace.mounts.pop();
        want.proxy.allow.clear();
        let cs = changes(Some(&sample()), &want);
        assert_eq!(
            kinds(&cs),
            [
                (Cost::Live, "allow_removed"),
                (Cost::Restart, "mount_removed"),
                (Cost::Rebuild, "image_changed")
            ]
        );
    }
}
