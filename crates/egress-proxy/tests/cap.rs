#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::thread;

use egress_proxy::ConnectionLimit;

#[test]
fn the_n_plus_first_connection_is_refused() {
    let limit = ConnectionLimit::new(2);
    let a = limit.try_acquire();
    let b = limit.try_acquire();
    assert!(a.is_some() && b.is_some());
    assert_eq!(limit.running(), 2);
    assert!(limit.try_acquire().is_none());
    assert_eq!(limit.running(), 2, "a refused attempt takes nothing");
}

#[test]
fn releasing_a_slot_lets_the_next_one_in() {
    let limit = ConnectionLimit::new(1);
    let slot = limit.try_acquire().unwrap();
    assert!(limit.try_acquire().is_none());
    drop(slot);
    assert_eq!(limit.running(), 0);
    assert!(limit.try_acquire().is_some());
}

#[test]
fn a_panicking_handler_releases_its_slot() {
    let limit = ConnectionLimit::new(1);
    let slot = limit.try_acquire().unwrap();
    let handler = thread::spawn(move || {
        let _slot = slot;
        panic!("handler failed");
    });
    assert!(handler.join().is_err());
    assert_eq!(limit.running(), 0);
    assert!(limit.try_acquire().is_some());
}

#[test]
fn threads_racing_for_slots_never_exceed_the_cap() {
    let limit = ConnectionLimit::new(8);
    let threads: Vec<_> = (0..32)
        .map(|_| {
            let limit = limit.clone();
            thread::spawn(move || limit.try_acquire())
        })
        .collect();
    // The slots are held until the end, so exactly 8 may have been granted.
    let held: Vec<_> = threads
        .into_iter()
        .filter_map(|t| t.join().unwrap())
        .collect();
    assert_eq!(held.len(), 8);
    assert_eq!(limit.running(), 8);
}
