//! `agent.log`: one line per event, never message text or the token. Kept under 1 MB, with one
//! older file beside it.

use std::io::Write;
use std::path::PathBuf;

const MAX_BYTES: u64 = 1024 * 1024;

pub struct Log {
    path: PathBuf,
    /// Also print to the terminal, for `once` and `setup`.
    echo: bool,
}

impl Log {
    pub fn new(home: &std::path::Path, echo: bool) -> Self {
        Self { path: home.join("agent.log"), echo }
    }

    pub fn info(&self, msg: &str) {
        self.write("info", msg);
    }

    pub fn warn(&self, msg: &str) {
        self.write("warn", msg);
    }

    fn write(&self, level: &str, msg: &str) {
        let line = format!("{} {level} {msg}\n", timestamp(crate::now_ms()));
        if self.echo {
            print!("{line}");
        }
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > MAX_BYTES) {
            let _ = std::fs::rename(&self.path, self.path.with_extension("log.1"));
        }
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// Milliseconds since 1970 as `2026-12-05T12:34:56Z`.
pub fn timestamp(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn timestamps() {
        assert_eq!(super::timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::timestamp(1_796_474_821_123), "2026-12-05T12:47:01Z");
        assert_eq!(super::timestamp(951_782_400_000), "2000-02-29T00:00:00Z");
    }
}
