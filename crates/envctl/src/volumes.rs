//! Which number belongs to which `volume` mount. See "Volume numbers" in
//! `docs/engine.md`.

use std::collections::{BTreeMap, BTreeSet};

/// The result of numbering the `volume` mounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbering {
    /// Every wanted `at` and its number.
    pub assigned: BTreeMap<String, u32>,
    /// Volumes whose `at` is no longer wanted. They stay, and only the
    /// removal command deletes them.
    pub kept_unused: BTreeMap<String, u32>,
}

/// Number the wanted `at`s. `previous` is every number the record holds,
/// used or kept: none of them is ever given to another `at`.
pub fn assign_volumes(previous: &BTreeMap<String, u32>, wanted: &[String]) -> Numbering {
    let mut assigned = BTreeMap::new();
    let mut used: BTreeSet<u32> = previous.values().copied().collect();
    let mut next = 1;
    for at in wanted {
        if assigned.contains_key(at) {
            continue;
        }
        let n = match previous.get(at) {
            Some(n) => *n,
            None => {
                while used.contains(&next) {
                    next += 1;
                }
                used.insert(next);
                next
            }
        };
        assigned.insert(at.clone(), n);
    }
    let kept_unused = previous
        .iter()
        .filter(|(at, _)| !assigned.contains_key(*at))
        .map(|(at, n)| (at.clone(), *n))
        .collect();
    Numbering {
        assigned,
        kept_unused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(items: &[(&str, u32)]) -> BTreeMap<String, u32> {
        items.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect()
    }

    fn ats(items: &[&str]) -> Vec<String> {
        items.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn the_first_volumes_are_numbered_from_one_in_file_order() {
        let n = assign_volumes(&BTreeMap::new(), &ats(&["/b", "/a"]));
        assert_eq!(n.assigned, map(&[("/b", 1), ("/a", 2)]));
        assert!(n.kept_unused.is_empty());
    }

    #[test]
    fn an_existing_at_keeps_its_number_whatever_the_order() {
        let prev = map(&[("/a", 1), ("/b", 2)]);
        let n = assign_volumes(&prev, &ats(&["/b", "/a"]));
        assert_eq!(n.assigned, prev);
        assert!(n.kept_unused.is_empty());
    }

    #[test]
    fn a_new_at_gets_the_lowest_number_never_used() {
        let prev = map(&[("/a", 1), ("/c", 3)]);
        let n = assign_volumes(&prev, &ats(&["/a", "/b", "/c"]));
        assert_eq!(n.assigned, map(&[("/a", 1), ("/b", 2), ("/c", 3)]));
    }

    #[test]
    fn a_number_of_a_gone_volume_is_never_reused() {
        let prev = map(&[("/a", 1), ("/b", 2)]);
        let n = assign_volumes(&prev, &ats(&["/b", "/c"]));
        assert_eq!(n.assigned, map(&[("/b", 2), ("/c", 3)]));
        assert_eq!(n.kept_unused, map(&[("/a", 1)]));
    }

    #[test]
    fn a_kept_volume_whose_at_returns_gets_its_number_back() {
        let prev = map(&[("/a", 1), ("/b", 2)]);
        // /a was dropped once and is wanted again.
        let n = assign_volumes(&prev, &ats(&["/a"]));
        assert_eq!(n.assigned, map(&[("/a", 1)]));
        assert_eq!(n.kept_unused, map(&[("/b", 2)]));
    }

    #[test]
    fn a_repeated_at_is_numbered_once() {
        let n = assign_volumes(&BTreeMap::new(), &ats(&["/a", "/a"]));
        assert_eq!(n.assigned, map(&[("/a", 1)]));
    }

    #[test]
    fn nothing_wanted_keeps_everything_unused() {
        let prev = map(&[("/a", 1)]);
        let n = assign_volumes(&prev, &[]);
        assert!(n.assigned.is_empty());
        assert_eq!(n.kept_unused, prev);
    }
}
