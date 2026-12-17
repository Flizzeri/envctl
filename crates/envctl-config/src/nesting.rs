//! Container paths, nesting, hidden and redacted paths, mount points and
//! the warnings about overlap and single files. See `docs/validation.md`,
//! "Container paths".

use crate::error::ConfigError;
use crate::hostfs::{FileKind, HostFs, is_inside};
use crate::model::{Access, Mount};
use crate::validate::{Bound, HostKind, ToCreate, Warning, shown};
use std::io;
use std::path::{Path, PathBuf};

/// What this stage found for one mount, besides errors.
#[derive(Debug, Clone)]
pub(crate) enum Extra {
    /// Bind mounts and volumes: mount points `apply` will create.
    ToCreate(Vec<ToCreate>),
    /// Hidden and redacted mounts: the host path covered.
    Covered {
        host: PathBuf,
        enclosing: usize,
        kind: HostKind,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Bind,
    Volume,
    Hidden,
    Redacted,
}

fn mode(m: &Mount) -> Mode {
    match m {
        Mount::Bind { .. } => Mode::Bind,
        Mount::Volume { .. } => Mode::Volume,
        Mount::Hidden { .. } => Mode::Hidden,
        Mount::Redacted { .. } => Mode::Redacted,
    }
}

fn at(m: &Mount) -> &Path {
    match m {
        Mount::Bind { at, .. }
        | Mount::Volume { at }
        | Mount::Hidden { at }
        | Mount::Redacted { at, .. } => Path::new(at.as_str()),
    }
}

const PLACES: &str = "`/work`, `/mnt`, `/srv` and `/data` and anything inside them; \
anything inside `/home/agent` (but not `/home/agent` itself); \
anything inside `/opt` except `/opt/envctl` and what is inside it";

/// Components are compared, not text: `/workspace` is not inside `/work`.
fn at_allowed(at: &Path) -> bool {
    ["/work", "/mnt", "/srv", "/data"]
        .iter()
        .any(|root| at.starts_with(root))
        || (at.starts_with("/home/agent") && at != Path::new("/home/agent"))
        || (at.starts_with("/opt") && at != Path::new("/opt") && !at.starts_with("/opt/envctl"))
}

/// The mount with the longest `at` that is a strict ancestor of mount `i`'s.
fn enclosing(mounts: &[Mount], i: usize) -> Option<usize> {
    let this = at(&mounts[i]);
    (0..mounts.len())
        .filter(|&j| j != i && this.starts_with(at(&mounts[j])) && this != at(&mounts[j]))
        .max_by_key(|&j| at(&mounts[j]).components().count())
}

fn name(mounts: &[Mount], i: usize) -> String {
    format!("mounts[{i}] (`{}`)", at(&mounts[i]).display())
}

fn err(path: String, message: String) -> ConfigError {
    ConfigError::new(path, None, message)
}

/// Why mount `i` may not sit where it does, by the nesting table.
fn nesting_violation(mounts: &[Mount], i: usize, enc: Option<usize>) -> Option<String> {
    let outer = enc.map(|j| (j, mode(&mounts[j])));
    let inside = |j: usize, what: &str| format!("it is inside {}, {what}", name(mounts, j));
    match (mode(&mounts[i]), outer) {
        (Mode::Bind | Mode::Volume, Some((j, Mode::Hidden | Mode::Redacted))) => {
            Some(inside(j, "which hides or redacts that path, so nothing can be mounted in it"))
        }
        (Mode::Bind | Mode::Volume, _) => None,
        (Mode::Hidden | Mode::Redacted, Some((_, Mode::Bind))) => None,
        (Mode::Hidden, Some((j, Mode::Volume))) => Some(inside(
            j,
            "a volume, so it hides nothing on the host",
        )),
        (Mode::Redacted, Some((j, Mode::Volume))) => Some(inside(
            j,
            "a volume, which holds no host file to redact",
        )),
        (Mode::Hidden | Mode::Redacted, Some((j, _))) => {
            Some(inside(j, "which is itself hidden or redacted"))
        }
        (Mode::Hidden, None) => Some(
            "nothing to hide: a hidden mount covers a path that a bind mount brings in, and no mount encloses it".into(),
        ),
        (Mode::Redacted, None) => Some(
            "nothing to redact: a redacted mount covers a file that a bind mount brings in, and no mount encloses it".into(),
        ),
    }
}

/// The error text for a host read that failed.
fn read_failed(path: &Path, e: &io::Error) -> String {
    format!("`{}` cannot be read: {e}", shown(path))
}

fn overlaps(fs: &dyn HostFs, a: &Path, b: &Path) -> Result<bool, String> {
    let f = |x: &Path, y: &Path| is_inside(fs, x, y).map_err(|e| e.to_string());
    Ok(f(a, b)? || f(b, a)?)
}

fn same_identity(fs: &dyn HostFs, a: &Path, b: &Path) -> Result<bool, String> {
    let f = |x: &Path, y: &Path| is_inside(fs, x, y).map_err(|e| e.to_string());
    Ok(f(a, b)? && f(b, a)?)
}

/// Walk `rest` below `base` with lstat. Returns what is at the end, or why
/// the walk failed.
fn covered_path(
    fs: &dyn HostFs,
    base: &Path,
    rest: &Path,
    redacted: bool,
) -> Result<(PathBuf, HostKind), String> {
    let count = rest.components().count();
    let mut cur = base.to_path_buf();
    for (n, c) in rest.components().enumerate() {
        cur.push(c);
        let last = n + 1 == count;
        let meta = match fs.symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(format!(
                    "`{}` does not exist; create it or remove the mount (envctl does not create it)",
                    shown(&cur)
                ));
            }
            Err(e) => return Err(read_failed(&cur, &e)),
        };
        match meta.kind {
            FileKind::Symlink => {
                let way = if last {
                    ""
                } else {
                    " on the way to the covered path"
                };
                return Err(format!(
                    "`{}` is a symbolic link{way}; the runtime would follow it, so what the agent sees would depend on where it points; hide the link's target, or replace the link",
                    shown(&cur)
                ));
            }
            FileKind::Directory if !last => {}
            _ if !last => {
                return Err(format!("`{}` is not a folder", shown(&cur)));
            }
            FileKind::File => return Ok((cur, HostKind::File)),
            FileKind::Directory if !redacted => return Ok((cur, HostKind::Directory)),
            FileKind::Directory => {
                return Err(format!(
                    "`{}` is a folder, but a redacted mount must cover a regular file (a dotenv file)",
                    shown(&cur)
                ));
            }
            other => {
                return Err(format!(
                    "`{}` is {}; only folders and regular files can be covered",
                    shown(&cur),
                    other
                ));
            }
        }
    }
    Err("the mount covers nothing".into())
}

/// Walk the mount point of a bind mount or volume below `base`: which
/// parts are missing, and whether anything in the way is wrong.
fn mount_point(
    fs: &dyn HostFs,
    base: &Path,
    rest: &Path,
    wanted: HostKind,
) -> Result<Vec<ToCreate>, String> {
    let count = rest.components().count();
    let mut cur = base.to_path_buf();
    let mut missing = Vec::new();
    for (n, c) in rest.components().enumerate() {
        cur.push(c);
        let last = n + 1 == count;
        let kind = if last { wanted } else { HostKind::Directory };
        if !missing.is_empty() {
            missing.push(ToCreate {
                path: cur.clone(),
                kind,
            });
            continue;
        }
        match fs.symlink_metadata(&cur) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing.push(ToCreate {
                    path: cur.clone(),
                    kind,
                });
            }
            Err(e) => return Err(read_failed(&cur, &e)),
            Ok(m) => match (m.kind, kind) {
                (FileKind::Symlink, _) => {
                    return Err(format!(
                        "`{}` is a symbolic link; a mount point may not be under or at a link, because the runtime would follow it",
                        shown(&cur)
                    ));
                }
                (FileKind::Directory, HostKind::Directory) | (FileKind::File, HostKind::File) => {}
                (found, _) => {
                    let want = match kind {
                        HostKind::Directory => "a folder",
                        HostKind::File => "a file",
                    };
                    let have = match found {
                        FileKind::Directory => "a folder",
                        FileKind::File => "a file",
                        other => {
                            return Err(format!(
                                "`{}` is {other}, but the mount needs {want} there",
                                shown(&cur)
                            ));
                        }
                    };
                    return Err(format!(
                        "mount point `{}` is {have}, but this mount is {want}",
                        shown(&cur)
                    ));
                }
            },
        }
    }
    Ok(missing)
}

pub(crate) fn check(
    fs: &dyn HostFs,
    mounts: &[Mount],
    bound: &[Option<Bound>],
    errors: &mut Vec<ConfigError>,
    warnings: &mut Vec<Warning>,
) -> Vec<Extra> {
    let n = mounts.len();
    let mut extras: Vec<Extra> = (0..n).map(|_| Extra::ToCreate(Vec::new())).collect();
    let enc: Vec<Option<usize>> = (0..n).map(|i| enclosing(mounts, i)).collect();
    let at_path = |i: usize| format!("mounts[{i}].at");

    // Where mounts may go, and the nesting table.
    let mut placed = vec![true; n];
    for i in 0..n {
        let this = at(&mounts[i]);
        if !at_allowed(this) {
            placed[i] = false;
            errors.push(err(
                at_path(i),
                format!(
                    "`{}` is not a place the workspace gives to mounts. Allowed: {PLACES}",
                    this.display()
                ),
            ));
        } else if let Some(why) = nesting_violation(mounts, i, enc[i]) {
            placed[i] = false;
            errors.push(err(
                at_path(i),
                format!("`{}` cannot go here: {why}", this.display()),
            ));
        }
    }

    // The enclosing bind mount's resolved path, when it is one.
    let host_of = |i: usize| -> Option<(usize, &Path)> {
        let j = enc[i]?;
        let b = bound[j].as_ref()?;
        (mode(&mounts[j]) == Mode::Bind).then_some((j, b.resolved.as_path()))
    };
    let rest_of = |i: usize, j: usize| -> PathBuf {
        at(&mounts[i])
            .strip_prefix(at(&mounts[j]))
            .map(Path::to_path_buf)
            .unwrap_or_default()
    };

    // Hidden and redacted: the covered path.
    let mut covered: Vec<Option<(PathBuf, HostKind, usize)>> = vec![None; n];
    for i in 0..n {
        let m = mode(&mounts[i]);
        if !placed[i] || !matches!(m, Mode::Hidden | Mode::Redacted) {
            continue;
        }
        let Some((j, base)) = host_of(i) else {
            continue;
        };
        match covered_path(fs, base, &rest_of(i, j), m == Mode::Redacted) {
            Ok((p, k)) => covered[i] = Some((p, k, j)),
            Err(why) => errors.push(err(
                at_path(i),
                format!(
                    "{} covers a path in {}: {why}",
                    name(mounts, i),
                    name(mounts, j)
                ),
            )),
        }
    }
    // It must not be reachable through another bind mount.
    for i in 0..n {
        let Some((cov, _, j)) = &covered[i] else {
            continue;
        };
        for k in 0..n {
            if k == *j || k == i || mode(&mounts[k]) != Mode::Bind {
                continue;
            }
            let Some(bk) = &bound[k] else { continue };
            let reachable = overlaps(fs, cov, &bk.resolved).and_then(|o| {
                if !o {
                    return Ok(false);
                }
                // Another hidden or redacted mount enclosed by `k` that
                // covers the same path is the exception.
                for m in 0..n {
                    if m != i
                        && enc[m] == Some(k)
                        && let Some((cm, _, _)) = &covered[m]
                        && same_identity(fs, cm, cov)?
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            });
            match reachable {
                Ok(false) => {}
                Ok(true) => errors.push(err(
                    at_path(i),
                    format!(
                        "{} covers `{}`, but {} (resolved `{}`) overlaps it, so some of that content is visible there, uncovered. Hide it in {} too, or do not mount it",
                        name(mounts, i),
                        shown(cov),
                        name(mounts, k),
                        shown(&bk.resolved),
                        name(mounts, k),
                    ),
                )),
                Err(why) => errors.push(err(at_path(i), format!("cannot compare with {}: {why}", name(mounts, k)))),
            }
        }
    }
    for i in 0..n {
        if let Some((host, kind, j)) = covered[i].take() {
            extras[i] = Extra::Covered {
                host,
                enclosing: j,
                kind,
            };
        }
    }

    // Mount points of bind mounts and volumes inside a bind mount.
    for i in 0..n {
        let wanted = match mode(&mounts[i]) {
            Mode::Volume => HostKind::Directory,
            Mode::Bind => match &bound[i] {
                Some(b) => b.kind,
                None => continue,
            },
            _ => continue,
        };
        let Some((j, base)) = host_of(i) else {
            continue;
        };
        if !placed[i] {
            continue;
        }
        match mount_point(fs, base, &rest_of(i, j), wanted) {
            Ok(list) => extras[i] = Extra::ToCreate(list),
            Err(why) => errors.push(err(
                at_path(i),
                format!(
                    "{} needs a mount point in {}: {why}",
                    name(mounts, i),
                    name(mounts, j)
                ),
            )),
        }
    }

    // Warnings: single files, overlapping rw and ro.
    for i in 0..n {
        let (Mount::Bind { access, .. }, Some(b)) = (&mounts[i], &bound[i]) else {
            continue;
        };
        if *access == Access::ReadWrite && b.kind == HostKind::File {
            warnings.push(Warning {
                path: format!("mounts[{i}].host"),
                message: format!(
                    "`{}` is a single file mounted read-write. Many tools save a file by writing a new one and renaming it over the old (rename-on-save): inside the container the mount then still shows the old file, and on the host the change can be lost. Mount the folder instead",
                    shown(&b.resolved)
                ),
            });
        }
    }
    for i in 0..n {
        for j in 0..n {
            let (
                Mount::Bind {
                    access: Access::ReadOnly,
                    ..
                },
                Mount::Bind {
                    access: Access::ReadWrite,
                    ..
                },
            ) = (&mounts[i], &mounts[j])
            else {
                continue;
            };
            let (Some(bi), Some(bj)) = (&bound[i], &bound[j]) else {
                continue;
            };
            match overlaps(fs, &bi.resolved, &bj.resolved) {
                Ok(false) => {}
                Ok(true) => warnings.push(Warning {
                    path: format!("mounts[{i}].mode"),
                    message: format!(
                        "this read-only mount's content is reachable read-write through {}, so read-only does not protect it",
                        name(mounts, j)
                    ),
                }),
                Err(why) => errors.push(err(
                    format!("mounts[{i}].host"),
                    format!("cannot compare with {}: {why}", name(mounts, j)),
                )),
            }
        }
    }
    extras
}
