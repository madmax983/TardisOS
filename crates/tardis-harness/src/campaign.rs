//! The log of a long run of kill schedules.
//!
//! The definition of done asks for 1,000 kill schedules. That run takes hours, so it
//! can be split over several invocations and resumed after an interruption: every
//! schedule appends one line with its seed and outcome to a log file, and a schedule
//! whose seed the log already records as passed is not run again.
//!
//! A line is `ok seed=<seed> <detail>` or `FAIL seed=<seed> <detail>`.
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::kill::Seed;

/// The outcome of one schedule, as logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleOutcome {
    /// The seed of the schedule.
    pub seed: Seed,
    /// Whether every property held.
    pub passed: bool,
    /// The schedule and what it showed, on one line.
    pub detail: String,
}

/// An append-only log of schedule outcomes.
#[derive(Debug)]
pub struct ScheduleLog {
    path: PathBuf,
    file: File,
    passed: HashSet<Seed>,
}

/// The seed and verdict of one line of the log; `None` for a line that is not an
/// outcome, such as one cut by an interruption.
fn parse_line(line: &str) -> Option<(Seed, bool)> {
    let (verdict, rest) = line.split_once(" seed=")?;
    let passed = match verdict {
        "ok" => true,
        "FAIL" => false,
        _ => return None,
    };
    let seed = rest.split(' ').next()?.parse().ok()?;
    Some((Seed(seed), passed))
}

impl ScheduleLog {
    /// Opens the log at `path`, creating it when it does not exist, and reads the
    /// outcomes already in it.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or opened for appending.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let existing = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        let passed = existing
            .lines()
            .filter_map(parse_line)
            .filter_map(|(seed, passed)| passed.then_some(seed))
            .collect();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        if !existing.is_empty() && !existing.ends_with('\n') {
            // An interruption cut the last line; keep the next one apart from it.
            file.write_all(b"\n")
                .with_context(|| format!("writing {}", path.display()))?;
        }
        Ok(Self { path, file, passed })
    }

    /// Whether the log records that the schedule of `seed` passed.
    #[must_use]
    pub fn has_passed(&self, seed: Seed) -> bool {
        self.passed.contains(&seed)
    }

    /// How many distinct seeds the log records as passed.
    #[must_use]
    pub fn passed_count(&self) -> usize {
        self.passed.len()
    }

    /// The file of the log.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends an outcome and makes it durable.
    ///
    /// # Errors
    ///
    /// When the file cannot be written.
    pub fn record(&mut self, outcome: &ScheduleOutcome) -> Result<()> {
        let verdict = if outcome.passed { "ok" } else { "FAIL" };
        let detail = outcome.detail.replace('\n', " | ");
        let line = format!("{verdict} seed={} {detail}\n", outcome.seed);
        self.file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.sync_data())
            .with_context(|| format!("writing {}", self.path.display()))?;
        if outcome.passed {
            self.passed.insert(outcome.seed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn outcome(seed: u64, passed: bool, detail: &str) -> ScheduleOutcome {
        ScheduleOutcome {
            seed: Seed(seed),
            passed,
            detail: detail.to_owned(),
        }
    }

    #[test]
    fn outcomes_are_appended_and_found_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kills.log");
        let mut log = ScheduleLog::open(&path).unwrap();
        assert_eq!((log.passed_count(), log.path()), (0, path.as_path()));
        log.record(&outcome(7, true, "3 boots")).unwrap();
        log.record(&outcome(8, false, "boot 2: lost work\nsecond line"))
            .unwrap();
        assert!(log.has_passed(Seed(7)) && !log.has_passed(Seed(8)));
        drop(log);

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "ok seed=7 3 boots\nFAIL seed=8 boot 2: lost work | second line\n"
        );
        let mut log = ScheduleLog::open(&path).unwrap();
        assert!(log.has_passed(Seed(7)) && !log.has_passed(Seed(8)));
        // A failed schedule that passes on a later run counts as passed.
        log.record(&outcome(8, true, "again")).unwrap();
        assert_eq!(ScheduleLog::open(&path).unwrap().passed_count(), 2);
    }

    #[test]
    fn a_cut_last_line_is_ignored_and_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kills.log");
        std::fs::write(
            &path,
            "ok seed=1 fine\nnot a line\nok seed=x\nmaybe seed=3 x\nok seed=2",
        )
        .unwrap();
        let mut log = ScheduleLog::open(&path).unwrap();
        assert!(log.has_passed(Seed(1)) && log.has_passed(Seed(2)));
        assert_eq!(log.passed_count(), 2);
        log.record(&outcome(5, true, "")).unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .ends_with("ok seed=2\nok seed=5 \n"));
    }

    #[test]
    fn a_log_that_cannot_be_opened_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ScheduleLog::open(dir.path()).is_err());
        assert!(ScheduleLog::open(dir.path().join("no/such/dir/kills.log")).is_err());
    }

    proptest! {
        #[test]
        fn every_recorded_line_parses_back(seed in any::<u64>(), passed in any::<bool>(), detail in "[ -~\n]{0,40}") {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("kills.log");
            ScheduleLog::open(&path).unwrap().record(&outcome(seed, passed, &detail)).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            prop_assert_eq!(text.lines().count(), 1);
            prop_assert_eq!(parse_line(text.trim_end_matches('\n')), Some((Seed(seed), passed)));
        }
    }
}
