//! An in-memory [`HostFs`] for tests, behind the `testing` cargo feature.
//!
//! It is a cargo feature rather than `#[cfg(test)]` because `#[cfg(test)]`
//! code is invisible to integration tests (`tests/*.rs`) and to other
//! crates. The crate's own dev-dependency on itself turns the feature on
//! for `cargo test`, so production builds never contain it.

use crate::hostfs::{FileKind, HostFs, Identity, Meta};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};

const MAX_LINK_HOPS: usize = 40;

#[derive(Debug, Clone)]
enum NodeKind {
    Dir,
    File,
    Socket,
    Other,
    Symlink(PathBuf),
}

#[derive(Debug, Clone)]
struct Node {
    kind: NodeKind,
    id: u64,
    unreadable: bool,
    /// Set by [`FakeFs::mode`]; else the usual mode for the kind.
    mode: Option<u32>,
}

enum Piece {
    Root,
    Parent,
    Name(OsString),
}

/// A tree of declared paths. Paths are absolute and spelled exactly as
/// declared: the fake is case-sensitive, so a case alias is declared with
/// [`FakeFs::alias`].
#[derive(Debug, Clone)]
pub struct FakeFs {
    nodes: BTreeMap<PathBuf, Node>,
    next_id: u64,
}

impl Default for FakeFs {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeFs {
    /// A filesystem holding only `/`.
    pub fn new() -> Self {
        let mut fs = Self {
            nodes: BTreeMap::new(),
            next_id: 1,
        };
        fs.insert(Path::new("/"), NodeKind::Dir);
        fs
    }

    fn insert(&mut self, path: &Path, kind: NodeKind) {
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(
            path.to_path_buf(),
            Node {
                kind,
                id,
                unreadable: false,
                mode: None,
            },
        );
    }

    fn declare(&mut self, path: &Path, kind: NodeKind) -> &mut Self {
        assert!(path.is_absolute(), "fake paths must be absolute: {path:?}");
        for parent in path.ancestors().skip(1) {
            if !self.nodes.contains_key(parent) {
                self.insert(parent, NodeKind::Dir);
            }
        }
        self.insert(path, kind);
        self
    }

    /// A directory. Missing parents become directories too.
    pub fn dir(&mut self, path: impl AsRef<Path>) -> &mut Self {
        self.declare(path.as_ref(), NodeKind::Dir)
    }

    pub fn file(&mut self, path: impl AsRef<Path>) -> &mut Self {
        self.declare(path.as_ref(), NodeKind::File)
    }

    pub fn socket(&mut self, path: impl AsRef<Path>) -> &mut Self {
        self.declare(path.as_ref(), NodeKind::Socket)
    }

    /// A device, a pipe, or anything else that is not a file or folder.
    pub fn other(&mut self, path: impl AsRef<Path>) -> &mut Self {
        self.declare(path.as_ref(), NodeKind::Other)
    }

    /// A symbolic link at `link` pointing at `target` (absolute or relative
    /// to the link's folder). The target need not exist.
    pub fn symlink(&mut self, link: impl AsRef<Path>, target: impl AsRef<Path>) -> &mut Self {
        self.declare(
            link.as_ref(),
            NodeKind::Symlink(target.as_ref().to_path_buf()),
        )
    }

    /// Declare `path` as another spelling of the already declared
    /// `existing`: same kind, same identity. Models a case-insensitive disk
    /// or a firmlink. Descendants are declared separately, under either
    /// spelling.
    pub fn alias(&mut self, path: impl AsRef<Path>, existing: impl AsRef<Path>) -> &mut Self {
        let node = self
            .nodes
            .get(existing.as_ref())
            .unwrap_or_else(|| panic!("alias target not declared: {:?}", existing.as_ref()))
            .clone();
        self.declare(path.as_ref(), NodeKind::Dir);
        self.nodes.insert(path.as_ref().to_path_buf(), node);
        self
    }

    /// Set the permission bits of the declared `path`.
    pub fn mode(&mut self, path: impl AsRef<Path>, mode: u32) -> &mut Self {
        let node = self
            .nodes
            .get_mut(path.as_ref())
            .unwrap_or_else(|| panic!("not declared: {:?}", path.as_ref()));
        node.mode = Some(mode);
        self
    }

    /// Make every access to `path` fail with `PermissionDenied`.
    pub fn unreadable(&mut self, path: impl AsRef<Path>) -> &mut Self {
        let node = self
            .nodes
            .get_mut(path.as_ref())
            .unwrap_or_else(|| panic!("not declared: {:?}", path.as_ref()));
        node.unreadable = true;
        self
    }

    /// Walk `path`; the last component is followed when `follow_last`.
    fn walk(&self, path: &Path, follow_last: bool) -> io::Result<(PathBuf, &Node)> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not absolute: {}", path.display()),
            ));
        }
        let mut queue: VecDeque<Piece> = pieces(path).collect();
        let mut cur = PathBuf::from("/");
        let mut hops = 0;
        while let Some(piece) = queue.pop_front() {
            match piece {
                Piece::Root => cur = PathBuf::from("/"),
                Piece::Parent => {
                    cur.pop();
                }
                Piece::Name(name) => {
                    let candidate = cur.join(&name);
                    let node = self.nodes.get(&candidate).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "no such file or directory")
                    })?;
                    check_readable(node)?;
                    let is_last = queue.is_empty();
                    match &node.kind {
                        NodeKind::Symlink(target) if follow_last || !is_last => {
                            hops += 1;
                            if hops > MAX_LINK_HOPS {
                                return Err(io::Error::other("too many levels of symbolic links"));
                            }
                            for p in pieces(target).collect::<Vec<_>>().into_iter().rev() {
                                queue.push_front(p);
                            }
                        }
                        NodeKind::Dir => cur = candidate,
                        _ if is_last => cur = candidate,
                        _ => {
                            return Err(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                "not a directory",
                            ));
                        }
                    }
                }
            }
        }
        let node = self
            .nodes
            .get(&cur)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file or directory"))?;
        check_readable(node)?;
        Ok((cur, node))
    }
}

fn check_readable(node: &Node) -> io::Result<()> {
    if node.unreadable {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "permission denied",
        ))
    } else {
        Ok(())
    }
}

fn pieces(path: &Path) -> impl Iterator<Item = Piece> + '_ {
    path.components().filter_map(|c| match c {
        Component::RootDir => Some(Piece::Root),
        Component::ParentDir => Some(Piece::Parent),
        Component::Normal(n) => Some(Piece::Name(n.to_os_string())),
        Component::CurDir | Component::Prefix(_) => None,
    })
}

fn meta(node: &Node) -> Meta {
    let kind = match node.kind {
        NodeKind::Dir => FileKind::Directory,
        NodeKind::File => FileKind::File,
        NodeKind::Socket => FileKind::Socket,
        NodeKind::Other => FileKind::Other,
        NodeKind::Symlink(_) => FileKind::Symlink,
    };
    Meta {
        kind,
        identity: Identity {
            dev: 1,
            ino: node.id,
        },
        mode: node.mode.unwrap_or(match node.kind {
            NodeKind::Dir => 0o755,
            NodeKind::Symlink(_) => 0o777,
            _ => 0o644,
        }),
    }
}

impl HostFs for FakeFs {
    fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        self.walk(path, true).map(|(p, _)| p)
    }

    fn metadata(&self, path: &Path) -> io::Result<Meta> {
        self.walk(path, true).map(|(_, n)| meta(n))
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<Meta> {
        self.walk(path, false).map(|(_, n)| meta(n))
    }
}
