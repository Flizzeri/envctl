//! The fake filesystem reports modes, as the real one does.

use envctl_config::HostFs;
use envctl_config::testing::FakeFs;
use std::path::Path;

#[test]
fn a_declared_path_has_the_usual_mode_for_its_kind_until_one_is_set() {
    let mut fs = FakeFs::new();
    fs.dir("/a/d").file("/a/f");
    assert_eq!(fs.metadata(Path::new("/a/d")).unwrap().mode, 0o755);
    assert_eq!(fs.metadata(Path::new("/a/f")).unwrap().mode, 0o644);
    fs.mode("/a/d", 0o775).mode("/a/f", 0o600);
    assert_eq!(fs.metadata(Path::new("/a/d")).unwrap().mode, 0o775);
    assert_eq!(fs.symlink_metadata(Path::new("/a/d")).unwrap().mode, 0o775);
    assert_eq!(fs.metadata(Path::new("/a/f")).unwrap().mode, 0o600);
}

#[test]
fn a_link_has_its_own_mode_and_lstat_does_not_follow_it() {
    let mut fs = FakeFs::new();
    fs.dir("/a/d").symlink("/a/l", "/a/d");
    fs.mode("/a/d", 0o775);
    assert_eq!(fs.metadata(Path::new("/a/l")).unwrap().mode, 0o775);
    assert_eq!(fs.symlink_metadata(Path::new("/a/l")).unwrap().mode, 0o777);
}
