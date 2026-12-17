//! Copying bytes between the client and the upstream connection.

use std::io::{self, Read, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::{Ended, Stream};

/// What a finished relay did.
pub(super) struct Relayed {
    pub(super) to_upstream: u64,
    pub(super) to_client: u64,
    pub(super) ended: Ended,
}

/// When bytes last moved in either direction, and whether the relay went
/// idle. Shared by both pumps, so one quiet direction does not end a relay
/// whose other direction is busy.
struct Activity {
    last: Mutex<Instant>,
    idle: AtomicBool,
}

impl Activity {
    fn touch(&self) {
        if let Ok(mut last) = self.last.lock() {
            *last = Instant::now();
        }
    }

    fn quiet_for(&self) -> Duration {
        self.last.lock().map_or(Duration::ZERO, |l| l.elapsed())
    }
}

/// Whether an error is a read or write timeout.
fn timed_out(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Close both connections in both directions and note that the relay went
/// idle, so every pump and both peers see the end.
fn go_idle(activity: &Activity, a: &dyn Stream, b: &dyn Stream) {
    activity.idle.store(true, Ordering::SeqCst);
    let _ = a.shutdown_both();
    let _ = b.shutdown_both();
}

/// Write all of `data` to `to`, adding what was written to `count`. A write
/// that blocks for the idle limit with no byte moving in either direction
/// ends the relay idle; partial progress counts as activity. Returns whether
/// everything was written.
fn send(
    from: &dyn Stream,
    to: &mut Box<dyn Stream>,
    mut data: &[u8],
    count: &mut u64,
    idle: Duration,
    activity: &Activity,
) -> bool {
    while !data.is_empty() {
        match to.write(data) {
            Ok(0) => return false,
            Ok(n) => {
                data = &data[n..];
                *count += n as u64;
                activity.touch();
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if timed_out(&e) => {
                let quiet = activity.quiet_for();
                if quiet >= idle {
                    go_idle(activity, from, &**to);
                    return false;
                }
                // The other direction moved meanwhile: wait out what is left.
                let _ = to.set_write_timeout(Some(idle - quiet));
            }
            Err(_) => return false,
        }
    }
    true
}

/// Copy until EOF, an error or the idle limit, adding to `count`. Returns
/// the total.
fn pump(
    from: &mut Box<dyn Stream>,
    to: &mut Box<dyn Stream>,
    mut count: u64,
    idle: Duration,
    activity: &Activity,
) -> u64 {
    let mut buf = [0u8; 16 * 1024];
    let _ = from.set_read_timeout(Some(idle));
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                activity.touch();
                if !send(&**from, to, &buf[..n], &mut count, idle, activity) {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if timed_out(&e) => {
                let quiet = activity.quiet_for();
                if quiet >= idle {
                    go_idle(activity, &**from, &**to);
                    break;
                }
                // The other direction moved meanwhile: wait out what is left.
                let _ = from.set_read_timeout(Some(idle - quiet));
            }
            Err(_) => break,
        }
    }
    count
}

/// Send `greeting` to the client, `prefix` to the upstream, then copy both
/// ways until both sides are done. When one side reaches EOF the write side
/// of the other is shut down. If nothing moves in either direction for
/// `idle`, both connections are closed. Returns the bytes sent upstream
/// (prefix included) and to the client (greeting excluded), and how it ended.
///
/// If the connections cannot be split, they come back with the error so the
/// caller can still answer the client.
pub(super) fn relay(
    client: Box<dyn Stream>,
    upstream: Box<dyn Stream>,
    greeting: &[u8],
    prefix: &[u8],
    idle: Duration,
) -> Result<Relayed, (Box<dyn Stream>, io::Error)> {
    let (mut client_read, mut upstream_write) = match (client.try_clone(), upstream.try_clone()) {
        (Ok(c), Ok(u)) => (c, u),
        (Err(e), _) | (_, Err(e)) => return Err((client, e)),
    };
    let mut client_write = client;
    let mut upstream_read = upstream;
    // A write blocked for the idle limit counts as idle too; the limit is on
    // the socket, so the clones share it.
    let _ = client_write.set_write_timeout(Some(idle));
    let _ = upstream_write.set_write_timeout(Some(idle));

    if client_write
        .write_all(greeting)
        .and_then(|()| client_write.flush())
        .is_err()
    {
        let _ = upstream_write.shutdown_write();
        let _ = client_write.shutdown_write();
        return Ok(Relayed {
            to_upstream: 0,
            to_client: 0,
            ended: Ended::Closed,
        });
    }

    let activity = Activity {
        last: Mutex::new(Instant::now()),
        idle: AtomicBool::new(false),
    };
    let activity = &activity;
    let (up, down) = thread::scope(|s| {
        let up = s.spawn(move || {
            let mut sent = 0;
            if send(
                &*client_read,
                &mut upstream_write,
                prefix,
                &mut sent,
                idle,
                activity,
            ) {
                sent = pump(&mut client_read, &mut upstream_write, sent, idle, activity);
            }
            let _ = upstream_write.shutdown_write();
            sent
        });
        let down = pump(&mut upstream_read, &mut client_write, 0, idle, activity);
        let _ = client_write.shutdown_write();
        (up.join().unwrap_or(0), down)
    });
    let ended = if activity.idle.load(Ordering::SeqCst) {
        Ended::Idle
    } else {
        Ended::Closed
    };
    Ok(Relayed {
        to_upstream: up,
        to_client: down,
        ended,
    })
}
