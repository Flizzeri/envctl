#![allow(clippy::unwrap_used, clippy::expect_used)]

use envctl_config::testing::FakeFs;
use envctl_config::{contains, is_inside};
use std::path::Path;

fn fs() -> FakeFs {
    let mut fs = FakeFs::new();
    fs.dir("/home/u/code/proj");
    fs.dir("/home/u/other");
    fs.symlink("/home/u/link", "/home/u/code");
    fs
}

fn inside(fs: &FakeFs, a: &str, b: &str) -> bool {
    is_inside(fs, Path::new(a), Path::new(b)).unwrap()
}

fn has(fs: &FakeFs, a: &str, b: &str) -> bool {
    contains(fs, Path::new(a), Path::new(b)).unwrap()
}

#[test]
fn plain_nesting() {
    let fs = fs();
    assert!(inside(&fs, "/home/u/code/proj", "/home/u/code"));
    assert!(inside(&fs, "/home/u/code/proj", "/"));
    assert!(!inside(&fs, "/home/u/code", "/home/u/code/proj"));
    assert!(has(&fs, "/home/u/code", "/home/u/code/proj"));
    assert!(!has(&fs, "/home/u/code/proj", "/home/u/code"));
}

#[test]
fn inside_includes_equality_and_contains_agrees() {
    let fs = fs();
    assert!(inside(&fs, "/home/u/code", "/home/u/code"));
    assert!(has(&fs, "/home/u/code", "/home/u/code"));
}

#[test]
fn unrelated_paths_are_neither() {
    let fs = fs();
    assert!(!inside(&fs, "/home/u/other", "/home/u/code"));
    assert!(!has(&fs, "/home/u/other", "/home/u/code"));
}

#[test]
fn a_symlink_alias_is_the_same_folder() {
    let fs = fs();
    assert!(inside(&fs, "/home/u/code/proj", "/home/u/link"));
    assert!(inside(&fs, "/home/u/link/proj", "/home/u/code"));
    assert!(inside(&fs, "/home/u/link", "/home/u/code"));
    assert!(has(&fs, "/home/u/link", "/home/u/code/proj"));
}

#[test]
fn a_case_alias_is_the_same_folder() {
    let mut fs = fs();
    // Like a case-insensitive disk: another spelling, same identity.
    fs.alias("/home/U/CODE", "/home/u/code");
    assert!(inside(&fs, "/home/u/code/proj", "/home/U/CODE"));
    assert!(inside(&fs, "/home/U/CODE", "/home/u/code"));
    assert!(has(&fs, "/home/U/CODE", "/home/u/code/proj"));
}

#[test]
fn an_unreadable_ancestor_is_an_error_not_false() {
    let mut fs = fs();
    fs.unreadable("/home/u/code");
    assert!(
        is_inside(
            &fs,
            Path::new("/home/u/code/proj"),
            Path::new("/home/u/other")
        )
        .is_err()
    );
    assert!(
        contains(
            &fs,
            Path::new("/home/u/other"),
            Path::new("/home/u/code/proj")
        )
        .is_err()
    );
}

#[test]
fn a_missing_path_is_an_error_not_false() {
    let fs = fs();
    assert!(is_inside(&fs, Path::new("/home/u/none"), Path::new("/home/u/code")).is_err());
    assert!(is_inside(&fs, Path::new("/home/u/code"), Path::new("/home/u/none")).is_err());
}
