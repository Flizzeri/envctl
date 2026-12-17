//! Copying bytes between the client and the upstream connection.

use std::io::{self, Read, Write};
use std::thread;

use super::Stream;

/// Copy until EOF or an error, adding to `count`. Returns the total.
fn pump<R: Read + ?Sized, W: Write + ?Sized>(from: &mut R, to: &mut W, mut count: u64) -> u64 {
    let mut buf = [0u8; 16 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
                count += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    count
}

/// Send `greeting` to the client, `prefix` to the upstream, then copy both
/// ways until both sides are done. When one side reaches EOF the write side
/// of the other is shut down. Returns the bytes sent upstream (prefix
/// included) and to the client (greeting excluded).
///
/// If the connections cannot be split, they come back with the error so the
/// caller can still answer the client.
pub(super) fn relay(
    client: Box<dyn Stream>,
    upstream: Box<dyn Stream>,
    greeting: &[u8],
    prefix: &[u8],
) -> Result<(u64, u64), (Box<dyn Stream>, io::Error)> {
    let (mut client_read, mut upstream_write) = match (client.try_clone(), upstream.try_clone()) {
        (Ok(c), Ok(u)) => (c, u),
        (Err(e), _) | (_, Err(e)) => return Err((client, e)),
    };
    let mut client_write = client;
    let mut upstream_read = upstream;

    if client_write
        .write_all(greeting)
        .and_then(|()| client_write.flush())
        .is_err()
    {
        let _ = upstream_write.shutdown_write();
        let _ = client_write.shutdown_write();
        return Ok((0, 0));
    }

    let (up, down) = thread::scope(|s| {
        let up = s.spawn(move || {
            let sent = match upstream_write.write_all(prefix) {
                Ok(()) => pump(&mut client_read, &mut upstream_write, prefix.len() as u64),
                Err(_) => 0,
            };
            let _ = upstream_write.shutdown_write();
            sent
        });
        let down = pump(&mut upstream_read, &mut client_write, 0);
        let _ = client_write.shutdown_write();
        (up.join().unwrap_or(0), down)
    });
    Ok((up, down))
}
