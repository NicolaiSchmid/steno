//! The log output of the shell and the CLI. A line never waits for its
//! output: it is queued for one writer thread per output, and a full queue
//! drops it.
//!
//! Every process logs to stderr from `warn` up. The desktop app also keeps
//! a log file ([`log_to_stderr_and_file`]): Steno's own lines from `info`
//! up, everything else from `warn` up, in [`RotatingFile`]s of at most
//! [`LOG_FILE_BYTES`] each, [`KEPT_LOG_FILES`] of them.
//!
//! **Privacy.** A line at any level kept by default carries ids, stages,
//! counts, durations, levels, formats, device and app names, and errors
//! only, never transcript text, a meeting or event title, an attendee's
//! name or email, audio or a secret; an error that may hold one goes to
//! `debug`, which no default filter keeps. Warnings about local files (a
//! settings file that did not parse, a folder that could not be written)
//! name the file's path, which holds the account's user name. The file
//! stays on the computer.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::prelude::*;

/// The shell's log filter when `RUST_LOG` is unset. The Convex client
/// logs every reconnect at `error` while June is unreachable; June mode
/// reports the sync's own outcome (`steno-june`), so its lines stay out.
pub const LOG_FILTER: &str = "warn,convex=off";

/// The log file's filter, whatever `RUST_LOG` says: Steno's crates (every
/// target starting `steno`) from `info`, the rest as [`LOG_FILTER`].
const LOG_FILE_FILTER: &str = "warn,steno=info,convex=off";

/// The size a log file grows to before the next line starts a new one.
const LOG_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// How many log files the folder keeps, the current one included.
const KEPT_LOG_FILES: usize = 7;

/// The lines the queue holds before it drops new ones: a few seconds of
/// `RUST_LOG=debug` at its busiest.
const QUEUED_LINES: usize = 4096;

/// How long [`flush_logs`] waits for each writer thread.
const FLUSH_PATIENCE: Duration = Duration::from_secs(1);

/// How long a panic waits for each writer thread before the panic message.
const PANIC_FLUSH_PATIENCE: Duration = Duration::from_millis(250);

/// The queues of the installed outputs, for [`flush_logs`].
static OUTPUTS: OnceLock<Vec<LineQueue>> = OnceLock::new();

/// Installs the log output: lines on stderr, filtered by `RUST_LOG`, else
/// by `default_filter`. A second call, or one after
/// [`log_to_stderr_and_file`], does nothing. A panic writes out the queued
/// lines (waiting at most a quarter of a second) before its message; a
/// panic inside [`steno_core::crash_log::expected`] does not. A line that
/// finds the queue full, or that stderr refuses, is dropped.
///
/// ```no_run
/// steno_services::log_to_stderr(steno_services::LOG_FILTER);
/// tracing::warn!("the handover identity is missing");
/// // Before `std::process::exit`, which ends the writer thread at once.
/// steno_services::flush_logs();
/// ```
pub fn log_to_stderr(default_filter: &str) {
    install(default_filter, None);
}

/// [`log_to_stderr`], and the log file in `folder` (created when missing)
/// with Steno's lines from `info` up. A folder that cannot be written loses the
/// file's lines, not stderr's.
///
/// ```no_run
/// steno_services::log_to_stderr_and_file(
///     steno_services::LOG_FILTER,
///     steno_core::StenoPaths::default_log_directory(),
/// );
/// ```
pub fn log_to_stderr_and_file(default_filter: &str, folder: impl Into<PathBuf>) {
    install(default_filter, Some(folder.into()));
}

fn install(default_filter: &str, folder: Option<PathBuf>) {
    if OUTPUTS.get().is_some() {
        return;
    }
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));
    let stderr = spawn_writer(std::io::stderr(), QUEUED_LINES);
    let file = folder.map(|folder| spawn_writer(RotatingFile::new(folder), QUEUED_LINES));
    let file_layer = file.clone().map(|queue| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(queue)
            .log_internal_errors(false)
            .with_filter(EnvFilter::new(LOG_FILE_FILTER))
    });
    let installed = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(stderr.clone())
                .log_internal_errors(false)
                .with_filter(filter),
        )
        .with(file_layer)
        .try_init();
    let queues = std::iter::once(stderr).chain(file).collect();
    if installed.is_ok() && OUTPUTS.set(queues).is_ok() {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            // A panic its caller catches and logs waits for nothing.
            if steno_core::crash_log::is_expected() {
                return;
            }
            flush_within(PANIC_FLUSH_PATIENCE);
            previous(panic);
        }));
    }
}

/// Writes out the lines queued so far, waiting at most a second per
/// output; a no-op before [`log_to_stderr`]. Call it before
/// `std::process::exit`, which ends the writer threads at once.
pub fn flush_logs() {
    flush_within(FLUSH_PATIENCE);
}

fn flush_within(patience: Duration) {
    for queue in OUTPUTS.get().into_iter().flatten() {
        queue.flush_within(patience);
    }
}

/// The log file: `steno.log` in its folder, renamed `steno.1.log` once it
/// reaches [`LOG_FILE_BYTES`], the older ones shifted up and the one past
/// [`KEPT_LOG_FILES`] removed. A file that cannot be opened is tried again
/// at the next line; meanwhile lines are lost.
struct RotatingFile {
    folder: PathBuf,
    /// The open `steno.log` and its size.
    file: Option<(File, u64)>,
}

impl RotatingFile {
    fn new(folder: PathBuf) -> Self {
        RotatingFile { folder, file: None }
    }

    /// `steno.log`, then `steno.1.log` and up.
    fn path(&self, number: usize) -> PathBuf {
        let name = match number {
            0 => "steno.log".to_owned(),
            number => format!("steno.{number}.log"),
        };
        self.folder.join(name)
    }

    fn open(&self) -> std::io::Result<(File, u64)> {
        std::fs::create_dir_all(&self.folder)?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path(0))?;
        let size = file.metadata()?.len();
        Ok((file, size))
    }

    /// Shifts every file up one number, dropping the last. A current file
    /// that cannot move (held open elsewhere on Windows) is emptied
    /// instead, or every next line would rotate the older ones away.
    fn rotate(&self) {
        let _ = std::fs::remove_file(self.path(KEPT_LOG_FILES - 1));
        for number in (0..KEPT_LOG_FILES - 1).rev() {
            if std::fs::rename(self.path(number), self.path(number + 1)).is_err() && number == 0 {
                let _ = File::create(self.path(0));
            }
        }
    }
}

impl Write for RotatingFile {
    /// Writes one line, starting a new file first when it would pass the
    /// cap (a line alone over the cap still goes into a file of its own).
    /// After a failed write the file is opened again at the next line: the
    /// folder may have gone.
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        let length = line.len() as u64;
        let (mut file, mut size) = match self.file.take() {
            Some(open) => open,
            None => self.open()?,
        };
        if size > 0 && size + length > LOG_FILE_BYTES {
            // Closed first: Windows renames no open file.
            drop(file);
            self.rotate();
            (file, size) = self.open()?;
        }
        file.write_all(line)?;
        self.file = Some((file, size + length));
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.as_mut().map_or(Ok(()), |(file, _)| file.flush())
    }
}

/// What the writer thread receives.
enum Message {
    Line(Vec<u8>),
    /// Answered once every line queued before it is written.
    Flush(SyncSender<()>),
}

/// The sending end of the writer thread's queue; the subscriber writes
/// each formatted line through it.
#[derive(Clone)]
struct LineQueue {
    sender: SyncSender<Message>,
    /// The lines dropped on a full queue since the writer last said so.
    dropped: Arc<AtomicUsize>,
}

impl LineQueue {
    /// Waits until the lines queued so far are written, or `patience`
    /// passed; whether they were.
    fn flush_within(&self, patience: Duration) -> bool {
        let deadline = Instant::now() + patience;
        let (done, written) = sync_channel(1);
        let mut flush = Message::Flush(done);
        // `SyncSender` has no `send_timeout`; a flush is rare enough to poll.
        while let Err(error) = self.sender.try_send(flush) {
            match error {
                TrySendError::Full(again) if Instant::now() < deadline => flush = again,
                _ => return false,
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        written
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok()
    }
}

impl Write for &LineQueue {
    /// Queues `line`, or drops and counts it when the queue is full; never
    /// waits.
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        if let Err(TrySendError::Full(_)) = self.sender.try_send(Message::Line(line.to_vec())) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LineQueue {
    type Writer = &'a LineQueue;

    fn make_writer(&'a self) -> Self::Writer {
        self
    }
}

/// Starts the thread that writes queued lines to `output`, holding at most
/// `capacity` of them; the thread ends when every queue handle is gone.
fn spawn_writer(output: impl Write + Send + 'static, capacity: usize) -> LineQueue {
    let (sender, lines) = sync_channel(capacity);
    let dropped = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&dropped);
    std::thread::Builder::new()
        .name("steno-log".to_owned())
        .spawn(move || write_lines(output, &lines, &counted))
        .expect("the log writer thread starts");
    LineQueue { sender, dropped }
}

fn write_lines(mut output: impl Write, lines: &Receiver<Message>, dropped: &AtomicUsize) {
    while let Ok(message) = lines.recv() {
        // Everything already queued, then one flush.
        for message in std::iter::once(message).chain(lines.try_iter()) {
            match message {
                Message::Line(line) => {
                    let _ = output.write_all(&line);
                }
                Message::Flush(done) => {
                    report_dropped(&mut output, dropped);
                    let _ = output.flush();
                    let _ = done.send(());
                }
            }
        }
        report_dropped(&mut output, dropped);
        let _ = output.flush();
    }
}

/// One line for the lines dropped since the last one, if any.
fn report_dropped(output: &mut impl Write, dropped: &AtomicUsize) {
    let count = dropped.swap(0, Ordering::Relaxed);
    if count > 0 {
        let _ = writeln!(output, "steno-log: {count} lines dropped");
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::spawn_writer;

    /// An output that records what is written to it; its writes wait while
    /// the test holds its lock.
    #[derive(Clone, Default)]
    struct Recorded(Arc<Mutex<Vec<u8>>>);

    impl Recorded {
        fn lines(&self) -> Vec<String> {
            String::from_utf8(self.0.lock().unwrap().clone())
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    impl Write for Recorded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The thread that logs goes on while stderr is stuck: further lines are
    /// dropped and counted, a flush gives up at its bound, and once stderr
    /// moves the queued lines come out in order, then the drop count.
    #[test]
    fn a_stalled_output_never_blocks_the_thread_that_logs() {
        let output = Recorded::default();
        let stall = output.0.lock().unwrap();
        let queue = spawn_writer(output.clone(), 4);
        // On a thread of its own, so a send that waits fails the test.
        let (logged, done) = std::sync::mpsc::channel();
        let writer = queue.clone();
        std::thread::spawn(move || {
            let subscriber = tracing_subscriber::fmt()
                .with_writer(writer)
                .with_ansi(false)
                .without_time()
                .with_target(false)
                .with_level(false)
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                for line in 0..1000 {
                    tracing::warn!("line {line}");
                }
            });
            let _ = logged.send(());
        });
        done.recv_timeout(Duration::from_secs(5))
            .expect("logging waited for the stalled output");
        assert!(!queue.flush_within(Duration::from_millis(50)));

        drop(stall);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !output
            .lines()
            .last()
            .is_some_and(|line| line.starts_with("steno-log:"))
        {
            assert!(Instant::now() < deadline, "no report: {:?}", output.lines());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(queue.flush_within(Duration::from_secs(10)));
        // The four queued lines and the one the writer held, if any.
        let mut lines = output.lines();
        let report = lines.pop().unwrap();
        let numbers: Vec<usize> = lines
            .iter()
            .map(|line| line.strip_prefix("line ").unwrap().parse().unwrap())
            .collect();
        assert!((4..=5).contains(&numbers.len()), "{numbers:?}");
        assert_eq!(numbers[0], 0, "{numbers:?}");
        assert!(numbers.is_sorted(), "{numbers:?}");
        assert_eq!(
            report,
            format!("steno-log: {} lines dropped", 1000 - numbers.len())
        );
    }

    /// Full files move up a number and the oldest beyond the kept count
    /// goes; a reopened file appends.
    #[test]
    fn the_log_file_rotates_at_its_cap_and_keeps_a_bounded_number() {
        use super::{KEPT_LOG_FILES, LOG_FILE_BYTES, RotatingFile};

        let folder = tempfile::tempdir().unwrap();
        let logs = folder.path().join("Logs");
        let mut line = vec![b'x'; 1023];
        line.push(b'\n');
        let per_file = usize::try_from(LOG_FILE_BYTES).unwrap() / line.len();
        let mut file = RotatingFile::new(logs.clone());
        for _ in 0..=per_file * (KEPT_LOG_FILES + 2) {
            file.write_all(&line).unwrap();
        }
        file.flush().unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&logs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let mut expected: Vec<String> = (1..KEPT_LOG_FILES)
            .map(|number| format!("steno.{number}.log"))
            .chain(["steno.log".to_owned()])
            .collect();
        expected.sort();
        assert_eq!(names, expected);
        for number in 1..KEPT_LOG_FILES {
            let size = std::fs::metadata(logs.join(format!("steno.{number}.log")))
                .unwrap()
                .len();
            assert_eq!(size, LOG_FILE_BYTES, "steno.{number}.log");
        }
        assert_eq!(
            std::fs::metadata(logs.join("steno.log")).unwrap().len(),
            line.len() as u64
        );

        // A later launch appends to the current file.
        let mut again = RotatingFile::new(logs.clone());
        again.write_all(&line).unwrap();
        assert_eq!(
            std::fs::metadata(logs.join("steno.log")).unwrap().len(),
            2 * line.len() as u64
        );
    }

    #[test]
    fn a_flush_answers_once_every_queued_line_is_written() {
        let output = Recorded::default();
        let queue = spawn_writer(output.clone(), 64);
        for line in 0..32 {
            // One write per line, as the subscriber writes them.
            (&queue)
                .write_all(format!("line {line}\n").as_bytes())
                .unwrap();
        }
        assert!(queue.flush_within(Duration::from_secs(10)));
        let expected: Vec<String> = (0..32).map(|line| format!("line {line}")).collect();
        assert_eq!(output.lines(), expected);
    }
}

// Unix only: there a closed terminal leaves the app running with failing
// stderr writes; on Windows it ends the process.
#[cfg(all(test, unix))]
mod closed_stderr {
    use std::process::{Command, Stdio};

    /// Set in the copy of this test binary the test runs.
    const LOGGING_CHILD: &str = "STENO_TEST_LOGGING_CHILD";

    /// A child logging to a stderr nobody reads loses the line but does not
    /// panic. `--nocapture`, or the harness would catch a panicking
    /// `eprintln!`.
    #[test]
    fn a_log_line_to_a_closed_stderr_is_dropped_without_a_panic() {
        if std::env::var_os(LOGGING_CHILD).is_some() {
            super::log_to_stderr(super::LOG_FILTER);
            tracing::warn!("a line nobody reads");
            super::flush_logs();
            return;
        }
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "logs::closed_stderr::a_log_line_to_a_closed_stderr_is_dropped_without_a_panic",
                "--nocapture",
            ])
            .env(LOGGING_CHILD, "1")
            .env_remove("RUST_LOG")
            .stdout(Stdio::piped())
            .stderr(writer)
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{}: {report}", child.status);
        // The test ran in the child, not a filter that matched nothing.
        assert!(report.contains("1 passed"), "{report}");
    }
}
