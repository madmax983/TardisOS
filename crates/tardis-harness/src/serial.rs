//! The serial stream of the kernel, as typed events.
//!
//! Serial output is the test oracle. The kernel prints one line per event, each ended by
//! a line feed:
//!
//! | Line | Event |
//! |---|---|
//! | `TICK <counter>` | [`SerialEvent::Tick`] |
//! | `COMMIT <epoch> <counter>` | [`SerialEvent::Commit`], printed only after the last flush of the commit returned |
//! | `RESUME <epoch> <counter>` | [`SerialEvent::Resume`], at boot |
//! | `NO VALID CHECKPOINT` | [`SerialEvent::NoValidCheckpoint`], at boot |
//! | `NO SUCH EPOCH <epoch>` | [`SerialEvent::NoSuchEpoch`], at boot, when the boot named an epoch that is not retained |
//! | `RETAIN <epoch> <parent> <counter>` | [`SerialEvent::Retain`], after the boot report, one per retained epoch, oldest first |
//! | `HALT <epoch>` | [`SerialEvent::Halt`], before a clean stop |
//! | `# <text>` | [`SerialEvent::Diagnostic`] |
//!
//! Numbers are decimal, without sign or leading zeros. Any other complete line is
//! [`SerialEvent::Garbage`]. A line that a `SIGKILL` cut before its line feed is never
//! parsed: `TICK 12` cut after `TICK 1` must not be read as counter 1. The unfinished
//! bytes stay in the [`LineSplitter`] and are returned by [`LineSplitter::finish`].
use std::fmt;

use tardis_slot::Epoch;

/// The value of the counter the task increments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Counter(pub u64);

impl fmt::Display for Counter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One complete line of serial output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SerialEvent {
    /// `TICK <counter>`: the task counted.
    Tick(Counter),
    /// `COMMIT <epoch> <counter>`: the kernel acknowledged a commit.
    Commit {
        /// The epoch that is now durable.
        epoch: Epoch,
        /// The counter value the checkpoint holds.
        counter: Counter,
    },
    /// `RESUME <epoch> <counter>`: the kernel recovered a checkpoint at boot.
    Resume {
        /// The epoch of the recovered checkpoint.
        epoch: Epoch,
        /// The counter value the recovered checkpoint holds.
        counter: Counter,
    },
    /// `NO VALID CHECKPOINT`: neither slot held a valid checkpoint at boot, or no
    /// retained epoch read back whole.
    NoValidCheckpoint,
    /// `NO SUCH EPOCH <epoch>`: the boot named an epoch the device does not retain.
    /// Nothing is resumed; the `RETAIN` lines and `HALT <newest>` follow.
    NoSuchEpoch(Epoch),
    /// `RETAIN <epoch> <parent> <counter>`: an epoch the device retains, listed after
    /// the boot report.
    Retain {
        /// The retained epoch.
        epoch: Epoch,
        /// The epoch its store was derived from; 0 for a first commit.
        parent: Epoch,
        /// The counter its `COMMIT` line announced.
        counter: Counter,
    },
    /// `HALT <epoch>`: the kernel stops cleanly after acknowledging this epoch.
    Halt(Epoch),
    /// `# <text>`: a diagnostic line. The text excludes the `# ` prefix.
    Diagnostic(String),
    /// A complete line that is none of the above, without its line feed.
    Garbage(Vec<u8>),
}

/// The classes of events a kill or a screendump can wait for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// [`SerialEvent::Tick`].
    Tick,
    /// [`SerialEvent::Commit`].
    Commit,
    /// The report at boot: [`SerialEvent::Resume`], [`SerialEvent::NoValidCheckpoint`] or
    /// [`SerialEvent::NoSuchEpoch`].
    BootReport,
    /// [`SerialEvent::Retain`].
    Retain,
    /// [`SerialEvent::Halt`].
    Halt,
    /// [`SerialEvent::Diagnostic`].
    Diagnostic,
    /// [`SerialEvent::Garbage`].
    Garbage,
}

impl SerialEvent {
    /// The class of this event.
    #[must_use]
    pub const fn kind(&self) -> EventKind {
        match self {
            Self::Tick(_) => EventKind::Tick,
            Self::Commit { .. } => EventKind::Commit,
            Self::Resume { .. } | Self::NoValidCheckpoint | Self::NoSuchEpoch(_) => {
                EventKind::BootReport
            }
            Self::Retain { .. } => EventKind::Retain,
            Self::Halt(_) => EventKind::Halt,
            Self::Diagnostic(_) => EventKind::Diagnostic,
            Self::Garbage(_) => EventKind::Garbage,
        }
    }

    /// Whether this is the report the kernel prints once at boot.
    #[must_use]
    pub const fn is_boot_report(&self) -> bool {
        matches!(
            self,
            Self::Resume { .. } | Self::NoValidCheckpoint | Self::NoSuchEpoch(_)
        )
    }
}

/// Writes the event as the kernel prints it, without the line feed.
///
/// Garbage is written lossily when it is not UTF-8.
impl fmt::Display for SerialEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tick(counter) => write!(f, "TICK {counter}"),
            Self::Commit { epoch, counter } => write!(f, "COMMIT {epoch} {counter}"),
            Self::Resume { epoch, counter } => write!(f, "RESUME {epoch} {counter}"),
            Self::NoValidCheckpoint => f.write_str("NO VALID CHECKPOINT"),
            Self::NoSuchEpoch(epoch) => write!(f, "NO SUCH EPOCH {epoch}"),
            Self::Retain {
                epoch,
                parent,
                counter,
            } => write!(f, "RETAIN {epoch} {parent} {counter}"),
            Self::Halt(epoch) => write!(f, "HALT {epoch}"),
            Self::Diagnostic(text) => write!(f, "# {text}"),
            Self::Garbage(bytes) => f.write_str(&String::from_utf8_lossy(bytes)),
        }
    }
}

/// Parses a decimal `u64` as the kernel prints it: digits only, no sign, no leading
/// zero except for `0` itself, and no overflow.
fn parse_number(text: &str) -> Option<u64> {
    let canonical = text == "0" || !text.starts_with('0');
    if text.is_empty() || !canonical || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Parses the numbers after a keyword: exactly `N` of them, separated by one space.
fn parse_numbers<const N: usize>(text: &str) -> Option<[u64; N]> {
    let mut numbers = [0; N];
    let mut parts = text.split(' ');
    for number in &mut numbers {
        *number = parse_number(parts.next()?)?;
    }
    parts.next().is_none().then_some(numbers)
}

/// Parses one complete line, given without its line feed.
///
/// One trailing carriage return is ignored. A line that matches no event of the
/// contract is [`SerialEvent::Garbage`]; parsing never fails.
#[must_use]
pub fn parse_line(line: &[u8]) -> SerialEvent {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let parsed = std::str::from_utf8(line).ok().and_then(|text| {
        if text == "NO VALID CHECKPOINT" {
            Some(SerialEvent::NoValidCheckpoint)
        } else if let Some(rest) = text.strip_prefix("TICK ") {
            parse_numbers(rest).map(|[counter]| SerialEvent::Tick(Counter(counter)))
        } else if let Some(rest) = text.strip_prefix("COMMIT ") {
            parse_numbers(rest).map(|[epoch, counter]| SerialEvent::Commit {
                epoch: Epoch(epoch),
                counter: Counter(counter),
            })
        } else if let Some(rest) = text.strip_prefix("RESUME ") {
            parse_numbers(rest).map(|[epoch, counter]| SerialEvent::Resume {
                epoch: Epoch(epoch),
                counter: Counter(counter),
            })
        } else if let Some(rest) = text.strip_prefix("NO SUCH EPOCH ") {
            parse_numbers(rest).map(|[epoch]| SerialEvent::NoSuchEpoch(Epoch(epoch)))
        } else if let Some(rest) = text.strip_prefix("RETAIN ") {
            parse_numbers(rest).map(|[epoch, parent, counter]| SerialEvent::Retain {
                epoch: Epoch(epoch),
                parent: Epoch(parent),
                counter: Counter(counter),
            })
        } else if let Some(rest) = text.strip_prefix("HALT ") {
            parse_numbers(rest).map(|[epoch]| SerialEvent::Halt(Epoch(epoch)))
        } else {
            text.strip_prefix("# ")
                .map(|rest| SerialEvent::Diagnostic(rest.to_owned()))
        }
    });
    parsed.unwrap_or_else(|| SerialEvent::Garbage(line.to_vec()))
}

/// Longest line the splitter buffers before it gives up waiting for a line feed.
pub const MAX_LINE_BYTES: usize = 4096;

/// Turns chunks of serial bytes into events, whatever the chunk boundaries.
#[derive(Debug, Default)]
pub struct LineSplitter {
    /// Bytes after the last line feed seen.
    pending: Vec<u8>,
}

impl LineSplitter {
    /// A splitter that has seen no bytes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Takes the next chunk and returns the events of the lines it completes.
    ///
    /// A run of more than [`MAX_LINE_BYTES`] bytes without a line feed is returned as
    /// [`SerialEvent::Garbage`] in pieces of that size, so a machine that prints no
    /// line feed cannot exhaust memory.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SerialEvent> {
        let mut events = Vec::new();
        for &byte in chunk {
            if byte == b'\n' {
                events.push(parse_line(&self.pending));
                self.pending.clear();
            } else {
                self.pending.push(byte);
                if self.pending.len() == MAX_LINE_BYTES {
                    events.push(SerialEvent::Garbage(std::mem::take(&mut self.pending)));
                }
            }
        }
        events
    }

    /// Ends the stream and returns the bytes of the last, unfinished line.
    ///
    /// The result is empty when the stream ended right after a line feed.
    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        self.pending
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn commit(epoch: u64, counter: u64) -> SerialEvent {
        SerialEvent::Commit {
            epoch: Epoch(epoch),
            counter: Counter(counter),
        }
    }

    fn resume(epoch: u64, counter: u64) -> SerialEvent {
        SerialEvent::Resume {
            epoch: Epoch(epoch),
            counter: Counter(counter),
        }
    }

    fn garbage(text: &str) -> SerialEvent {
        SerialEvent::Garbage(text.as_bytes().to_vec())
    }

    #[test]
    fn every_line_of_the_contract_parses() {
        assert_eq!(parse_line(b"TICK 0"), SerialEvent::Tick(Counter(0)));
        assert_eq!(parse_line(b"TICK 41"), SerialEvent::Tick(Counter(41)));
        assert_eq!(parse_line(b"COMMIT 3 90"), commit(3, 90));
        assert_eq!(parse_line(b"RESUME 3 90"), resume(3, 90));
        assert_eq!(
            parse_line(b"NO VALID CHECKPOINT"),
            SerialEvent::NoValidCheckpoint
        );
        assert_eq!(parse_line(b"HALT 7"), SerialEvent::Halt(Epoch(7)));
        assert_eq!(
            parse_line(b"NO SUCH EPOCH 2"),
            SerialEvent::NoSuchEpoch(Epoch(2))
        );
        assert_eq!(
            parse_line(b"RETAIN 12 6 66"),
            SerialEvent::Retain {
                epoch: Epoch(12),
                parent: Epoch(6),
                counter: Counter(66),
            }
        );
        assert_eq!(
            parse_line(b"# device looked blank"),
            SerialEvent::Diagnostic("device looked blank".to_owned())
        );
        assert_eq!(
            parse_line(b"TICK 18446744073709551615"),
            SerialEvent::Tick(Counter(u64::MAX))
        );
    }

    #[test]
    fn a_trailing_carriage_return_is_ignored() {
        assert_eq!(parse_line(b"TICK 5\r"), SerialEvent::Tick(Counter(5)));
        assert_eq!(parse_line(b"TICK 5\r\r"), garbage("TICK 5\r"));
    }

    #[test]
    fn lines_outside_the_contract_are_garbage() {
        for line in [
            "",
            "TICK",
            "TICK ",
            "TICK  5",
            "TICK 5 ",
            "TICK 5 6",
            "TICK -5",
            "TICK +5",
            "TICK 05",
            "TICK 00",
            "TICK 5x",
            "TICK 18446744073709551616",
            "tick 5",
            " TICK 5",
            "COMMIT 3",
            "COMMIT 3 4 5",
            "RESUME 3",
            "RESUME",
            "HALT",
            "HALT 1 2",
            "NO VALID CHECKPOINT ",
            "NO VALID",
            "NO SUCH EPOCH",
            "NO SUCH EPOCH 1 2",
            "NO SUCH EPOCH 01",
            "RETAIN 3 2",
            "RETAIN 3 2 1 0",
            "RETAIN 3  2 1",
            "#",
            "#no space",
            "K 91",
        ] {
            assert_eq!(parse_line(line.as_bytes()), garbage(line), "line {line:?}");
        }
        assert_eq!(
            parse_line(&[0xff, 0xfe, b'T']),
            SerialEvent::Garbage(vec![0xff, 0xfe, b'T'])
        );
    }

    #[test]
    fn kinds_follow_the_events() {
        assert_eq!(SerialEvent::Tick(Counter(1)).kind(), EventKind::Tick);
        assert_eq!(commit(1, 2).kind(), EventKind::Commit);
        assert_eq!(resume(1, 2).kind(), EventKind::BootReport);
        assert_eq!(SerialEvent::NoValidCheckpoint.kind(), EventKind::BootReport);
        assert_eq!(
            SerialEvent::NoSuchEpoch(Epoch(3)).kind(),
            EventKind::BootReport
        );
        let retain = SerialEvent::Retain {
            epoch: Epoch(3),
            parent: Epoch(2),
            counter: Counter(9),
        };
        assert_eq!(retain.kind(), EventKind::Retain);
        assert!(!retain.is_boot_report());
        assert!(SerialEvent::NoSuchEpoch(Epoch(3)).is_boot_report());
        assert_eq!(SerialEvent::Halt(Epoch(1)).kind(), EventKind::Halt);
        assert_eq!(
            SerialEvent::Diagnostic(String::new()).kind(),
            EventKind::Diagnostic
        );
        assert_eq!(garbage("x").kind(), EventKind::Garbage);
        assert!(resume(1, 2).is_boot_report());
        assert!(SerialEvent::NoValidCheckpoint.is_boot_report());
        assert!(!commit(1, 2).is_boot_report());
    }

    #[test]
    fn a_line_cut_by_a_kill_is_not_an_event() {
        let mut splitter = LineSplitter::new();
        let events = splitter.push(b"TICK 11\nTICK 1");
        assert_eq!(events, vec![SerialEvent::Tick(Counter(11))]);
        assert_eq!(splitter.finish(), b"TICK 1");
    }

    #[test]
    fn a_stream_that_ends_on_a_line_feed_has_no_tail() {
        let mut splitter = LineSplitter::new();
        assert_eq!(
            splitter.push(b"HALT 2\n"),
            vec![SerialEvent::Halt(Epoch(2))]
        );
        assert!(splitter.finish().is_empty());
    }

    #[test]
    fn a_line_without_end_is_cut_into_garbage() {
        let mut splitter = LineSplitter::new();
        let events = splitter.push(&vec![b'x'; MAX_LINE_BYTES * 2 + 3]);
        assert_eq!(events.len(), 2);
        assert!(events
            .iter()
            .all(|e| matches!(e, SerialEvent::Garbage(bytes) if bytes.len() == MAX_LINE_BYTES)));
        assert_eq!(splitter.finish(), b"xxx");
    }

    #[test]
    fn garbage_is_displayed_lossily() {
        assert_eq!(garbage("K 91").to_string(), "K 91");
        assert_eq!(
            SerialEvent::Garbage(vec![b'a', 0xff]).to_string(),
            "a\u{fffd}"
        );
    }

    /// Events as the kernel can print them: every one survives `Display` and `parse_line`.
    fn contract_event() -> impl Strategy<Value = SerialEvent> {
        prop_oneof![
            any::<u64>().prop_map(|c| SerialEvent::Tick(Counter(c))),
            (any::<u64>(), any::<u64>()).prop_map(|(e, c)| commit(e, c)),
            (any::<u64>(), any::<u64>()).prop_map(|(e, c)| resume(e, c)),
            Just(SerialEvent::NoValidCheckpoint),
            any::<u64>().prop_map(|e| SerialEvent::NoSuchEpoch(Epoch(e))),
            (any::<u64>(), any::<u64>(), any::<u64>()).prop_map(|(e, p, c)| SerialEvent::Retain {
                epoch: Epoch(e),
                parent: Epoch(p),
                counter: Counter(c),
            }),
            any::<u64>().prop_map(|e| SerialEvent::Halt(Epoch(e))),
            "[ -~]{0,40}".prop_map(SerialEvent::Diagnostic),
        ]
    }

    proptest! {
        #[test]
        fn display_and_parse_round_trip(event in contract_event()) {
            prop_assert_eq!(parse_line(event.to_string().as_bytes()), event);
        }

        #[test]
        fn parsing_never_panics(line in proptest::collection::vec(any::<u8>(), 0..64)) {
            let event = parse_line(&line);
            if let SerialEvent::Garbage(bytes) = event {
                let stripped = line.strip_suffix(b"\r").unwrap_or(&line);
                prop_assert_eq!(bytes, stripped);
            }
        }

        /// The events do not depend on how the stream is cut into chunks, and a stream
        /// cut anywhere yields a prefix of the events of the whole stream.
        #[test]
        fn chunking_and_cuts_do_not_change_events(
            events in proptest::collection::vec(contract_event(), 0..12),
            cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..6),
            kill in any::<prop::sample::Index>(),
        ) {
            let mut stream = Vec::new();
            for event in &events {
                stream.extend_from_slice(event.to_string().as_bytes());
                stream.push(b'\n');
            }
            let killed_at = kill.index(stream.len() + 1);
            let stream = &stream[..killed_at];
            let mut bounds: Vec<usize> = cuts.iter().map(|c| c.index(stream.len() + 1)).collect();
            bounds.extend([0, stream.len()]);
            bounds.sort_unstable();

            let mut splitter = LineSplitter::new();
            let mut seen = Vec::new();
            for pair in bounds.windows(2) {
                seen.extend(splitter.push(&stream[pair[0]..pair[1]]));
            }
            let tail = splitter.finish();

            let complete = stream.split(|b| *b == b'\n').count() - 1;
            prop_assert_eq!(&seen[..], &events[..complete]);
            let tail_start = stream.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            prop_assert_eq!(&tail[..], &stream[tail_start..]);
        }
    }
}
