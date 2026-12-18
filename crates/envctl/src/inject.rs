//! What a command needs from the machine besides files and programs: the
//! time, and a line typed by the user. Both are passed in, so tests need
//! neither a clock nor a keyboard.

use std::io::{self, BufRead};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The time, and waiting for it.
pub trait Clock {
    /// The time since the Unix epoch.
    fn now(&self) -> Duration;
    fn sleep(&self, d: Duration);
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// Where the user's answers come from.
pub trait LineSource {
    /// The next line without its line ending, or `None` at the end of the
    /// input.
    fn read_line(&self) -> io::Result<Option<String>>;
}

/// The real input: standard input.
#[derive(Debug, Clone, Copy, Default)]
pub struct StdinLines;

impl LineSource for StdinLines {
    fn read_line(&self) -> io::Result<Option<String>> {
        let mut line = String::new();
        if io::stdin().lock().read_line(&mut line)? == 0 {
            return Ok(None);
        }
        Ok(Some(line.trim_end_matches(['\n', '\r']).to_owned()))
    }
}
