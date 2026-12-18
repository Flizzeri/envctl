//! Bounded reading of a hook's standard input.

use std::os::fd::BorrowedFd;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error("input larger than {max} bytes")]
    TooLarge { max: usize },
    #[error("timed out after {0:?} reading the input")]
    TimedOut(Duration),
    #[error("cannot read the input ({0})")]
    Io(String),
}

/// Reads to end of file, at most `max` bytes, within `timeout` in total.
pub fn read_limited(
    fd: BorrowedFd<'_>,
    max: usize,
    timeout: Duration,
) -> Result<Vec<u8>, ReadError> {
    let deadline = Instant::now() + timeout;
    let mut data = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReadError::TimedOut(timeout));
        }
        let wait = Timespec {
            tv_sec: i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(left.subsec_nanos()),
        };
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        match poll(&mut fds, Some(&wait)) {
            Ok(0) => return Err(ReadError::TimedOut(timeout)),
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(e) => return Err(ReadError::Io(e.to_string())),
        }
        // At most one byte past the limit is needed to know it was passed.
        let want = chunk.len().min(max + 1 - data.len());
        match rustix::io::read(fd, &mut chunk[..want]) {
            Ok(0) => return Ok(data),
            Ok(n) => {
                data.extend_from_slice(&chunk[..n]);
                if data.len() > max {
                    return Err(ReadError::TooLarge { max });
                }
            }
            Err(Errno::INTR | Errno::AGAIN) => {}
            Err(e) => return Err(ReadError::Io(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use std::thread;

    use super::*;

    const LONG: Duration = Duration::from_secs(10);

    #[test]
    fn reads_everything_up_to_end_of_file() {
        let (mut w, r) = UnixStream::pair().unwrap();
        w.write_all(b"hello").unwrap();
        drop(w);
        assert_eq!(read_limited(r.as_fd(), 100, LONG).unwrap(), b"hello");
    }

    #[test]
    fn empty_input_is_empty() {
        let (w, r) = UnixStream::pair().unwrap();
        drop(w);
        assert_eq!(read_limited(r.as_fd(), 100, LONG).unwrap(), b"");
    }

    #[test]
    fn exactly_the_limit_is_allowed() {
        let (mut w, r) = UnixStream::pair().unwrap();
        let writer = thread::spawn(move || w.write_all(&vec![b'x'; 300_000]));
        let got = read_limited(r.as_fd(), 300_000, LONG).unwrap();
        assert_eq!(got.len(), 300_000);
        writer.join().unwrap().unwrap();
    }

    #[test]
    fn one_byte_over_the_limit_is_refused() {
        let (mut w, r) = UnixStream::pair().unwrap();
        let writer = thread::spawn(move || {
            let _ = w.write_all(&vec![b'x'; 300_001]);
        });
        assert_eq!(
            read_limited(r.as_fd(), 300_000, LONG),
            Err(ReadError::TooLarge { max: 300_000 })
        );
        drop(r);
        writer.join().unwrap();
    }

    #[test]
    fn a_silent_writer_times_out() {
        let (w, r) = UnixStream::pair().unwrap();
        let t = Duration::from_millis(150);
        assert_eq!(read_limited(r.as_fd(), 100, t), Err(ReadError::TimedOut(t)));
        drop(w);
    }

    #[test]
    fn a_slow_trickle_does_not_extend_the_deadline() {
        let (mut w, r) = UnixStream::pair().unwrap();
        let writer = thread::spawn(move || {
            for _ in 0..40 {
                if w.write_all(b"x").is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(25));
            }
        });
        let t = Duration::from_millis(200);
        assert_eq!(
            read_limited(r.as_fd(), 1000, t),
            Err(ReadError::TimedOut(t))
        );
        drop(r);
        writer.join().unwrap();
    }
}
