//! The tiers of `docs/validation.md`: refused, opt-in, allowed. The first
//! tier that applies decides.

use crate::hostfs::{FileKind, FsError, HostFs, is_inside};
use crate::model::Access;
use crate::protected::{Match, ProtectedLocation, credential_locations, refused_locations};
use crate::validate::{Inputs, shown};
use std::io;
use std::path::{Path, PathBuf};

/// The parts of a mount the tiers need.
pub(crate) struct MountInfo<'a> {
    pub written: &'a str,
    pub at: &'a str,
    pub access: Access,
    pub sensitive: bool,
}

#[derive(Clone, Copy)]
struct Relation {
    inside: bool,
    contains: bool,
}

impl Relation {
    fn verb(self) -> &'static str {
        match (self.inside, self.contains) {
            (true, true) => "is",
            (true, false) => "is inside",
            _ => "contains",
        }
    }
}

/// `Ok(credential locations covered)` or `Err(why the mount is refused)`.
pub(crate) fn check(
    fs: &dyn HostFs,
    inputs: &Inputs,
    resolved: &Path,
    info: &MountInfo<'_>,
) -> Result<Vec<PathBuf>, String> {
    let prefix = format!("`{}` resolves to `{}`", info.written, shown(resolved));
    let Some(home) = inputs.home() else {
        return Err(format!(
            "{prefix}, but the home folder is unknown (HOME is not set, empty or not absolute), \
             so the protected locations under it, such as `~/.ssh`, cannot be checked; \
             refusing every bind mount until it is known"
        ));
    };

    // Tier 1: refused, whatever `sensitive` says.
    for loc in refused_locations(inputs) {
        if loc.rw_only && info.access != Access::ReadWrite {
            continue;
        }
        if let Some(rel) = relate(fs, &loc, resolved)? {
            let advice = loc
                .advice
                .as_ref()
                .map_or_else(String::new, |a| format!(" {a}."));
            return Err(format!(
                "{prefix}, which {} {} (`{}`). This is always refused, with or without `sensitive`.{advice}",
                rel.verb(),
                loc.what,
                shown(&loc.path),
            ));
        }
    }

    // Tier 2: credentials need an explicit opt-in.
    let mut covered = Vec::new();
    for loc in credential_locations(inputs.platform, home) {
        if relate(fs, &loc, resolved)?.is_some() {
            covered.push(loc.path);
        }
    }
    if !covered.is_empty() && !info.sensitive {
        let names: Vec<String> = covered.iter().map(|p| format!("`{}`", shown(p))).collect();
        let mode = match info.access {
            Access::ReadOnly => "ro",
            Access::ReadWrite => "rw",
        };
        return Err(format!(
            "{prefix}, which covers credential locations: {}. \
             Mounting them needs an explicit opt-in: add `sensitive = true` to the mount, \
             as in `{{ host = \"{}\", at = \"{}\", mode = \"{mode}\", sensitive = true }}`",
            names.join(", "),
            info.written,
            info.at,
        ));
    }
    Ok(covered)
}

/// Is `a` inside `b`, where `b` may have vanished: then it is not.
fn inside(fs: &dyn HostFs, a: &Path, b: &Path) -> Result<bool, FsError> {
    match is_inside(fs, a, b) {
        Err(e) if e.source.kind() == io::ErrorKind::NotFound => Ok(false),
        other => other,
    }
}

/// How the mount relates to the location, if the location applies.
/// A location that does not exist is skipped; one that exists but cannot be
/// read refuses the mount.
fn relate(
    fs: &dyn HostFs,
    loc: &ProtectedLocation,
    mount: &Path,
) -> Result<Option<Relation>, String> {
    let unchecked = |path: &Path, e: &dyn std::fmt::Display| {
        format!(
            "{} `{}` could not be checked ({e}), so the mount is refused",
            loc.what,
            shown(path)
        )
    };
    let own = match fs.symlink_metadata(&loc.path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unchecked(&loc.path, &e)),
    };

    for exception in &loc.exceptions {
        if inside(fs, mount, exception).map_err(|e| unchecked(exception, &e.source))? {
            return Ok(None);
        }
    }

    let mut rel = Relation {
        inside: false,
        contains: false,
    };
    match fs.resolve(&loc.path) {
        Ok(target) => {
            rel.inside = inside(fs, mount, &target).map_err(|e| unchecked(&target, &e.source))?;
            rel.contains = inside(fs, &target, mount).map_err(|e| unchecked(&target, &e.source))?;
        }
        // A dangling link: only its own name is left to check.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(unchecked(&loc.path, &e)),
    }
    // A link is also checked under its own name: a mount containing the
    // link's parent folder covers the link.
    if own.kind == FileKind::Symlink
        && loc.matching == Match::Overlap
        && let Some(parent) = loc.path.parent()
    {
        let parent = fs.resolve(parent).map_err(|e| unchecked(parent, &e))?;
        rel.contains |= inside(fs, &parent, mount).map_err(|e| unchecked(&parent, &e.source))?;
    }

    let applies = match loc.matching {
        Match::Overlap => rel.inside || rel.contains,
        Match::Inside => rel.inside,
        Match::Exact => rel.inside && rel.contains,
    };
    Ok(applies.then_some(rel))
}
