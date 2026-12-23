//! Running a user's script, after the originals'
//! `ProcessProvider.StartAndCapture`: what the *Custom Script* connections
//! of every personality share. The variables of each event are its own
//! (`custom_script` has Sonarr's and says where the others are).
//!
//! The script is started by its path, with no arguments and no shell in
//! between, in the daemon's working directory and with the daemon's
//! environment, the event's variables added. What it prints is logged. Two
//! things differ from the originals, which wait for a script for as long as
//! it runs (`docs/DESIGN.md`, section 21.22): the event that started it
//! waits [`WAIT`] at most, and a script is stopped after [`LIMIT`].

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::oneshot;

use super::Statuses;
use crate::sync::Recover;

/// How long an event waits for its script before it goes on without it.
/// Long enough for a script that copies or notifies to see the files as the
/// original shows them, before the download is removed from its client.
pub const WAIT: Duration = Duration::from_secs(5 * 60);

/// How long a script may run before it is stopped.
pub const LIMIT: Duration = Duration::from_secs(24 * 3600);

/// How long the *Test* button's run may take: a request waits for it.
pub const TEST_LIMIT: Duration = Duration::from_secs(5 * 60);

/// Events of one connection that can wait for its script.
const MAX_WAITING: usize = 1000;

/// What is logged and kept of a script's output; the rest is read and
/// dropped. A line counts for its length and [`LINE_COST`].
const MAX_OUTPUT: usize = 256 * 1024;
const LINE_COST: usize = 100;
const MAX_LINE: usize = 8 * 1024;

/// How long the output may stay open once the script is over (a program it
/// left in the background holds it).
const OUTPUT_GRACE: Duration = Duration::from_secs(2);

/// The environment variables of an event, in the originals' order.
///
/// The originals fill a `StringDictionary`, which lower-cases its keys:
/// `Sonarr_EventType` in their source is `sonarr_eventtype` to the script.
/// A null value reaches it as an empty one from an original on .NET 6
/// (Sonarr) or 8 (Lidarr), and not at all from one on .NET 10 (Radarr and
/// Prowlarr, whose own values are never null).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Variables(Vec<(String, String)>);

impl Variables {
    /// Add a variable, named as the original's source names it. A value is
    /// cut at a NUL byte, where the script would stop reading it anyway:
    /// .NET hands it over as it is, and Rust refuses to start.
    pub fn set(&mut self, name: &str, value: impl Into<String>) -> &mut Self {
        let mut value = value.into();
        if let Some(nul) = value.find('\0') {
            value.truncate(nul);
        }
        self.0.push((name.to_ascii_lowercase(), value));
        self
    }

    /// The same for a value the original may have null, on .NET 10:
    /// the script is then started without the variable.
    pub fn set_if_some(&mut self, name: &str, value: Option<impl Into<String>>) -> &mut Self {
        if let Some(value) = value {
            self.set(name, value);
        }
        self
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// What a script printed so far, and how much more is taken.
struct Output {
    lines: Vec<String>,
    room: usize,
}

/// Run the script at `path` and give its exit code (128 and the signal's
/// number when one ended it, as .NET has it). An error when it could not be
/// started, or had to be stopped after `limit`.
///
/// The process is started and waited for off the runtime's threads. It is
/// not stopped when this future is dropped.
pub async fn run(path: &str, variables: &Variables, limit: Duration) -> Result<i32, String> {
    if !path.starts_with('/') {
        // Never looked for on the `PATH`.
        return Err(format!("Invalid Path: '{path}'"));
    }
    tracing::debug!("Executing external script: {path}");
    let mut command = tokio::process::Command::new(path);
    for (name, value) in variables.iter() {
        tracing::trace!("Setting environment variable '{name}' to '{value}'");
        command.env(name, value);
    }
    command
        // The originals give it an input nobody writes to, on which a
        // script that reads waits forever.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A group of its own, for what it starts to be stopped with it.
        .process_group(0);
    let script = path.to_string();
    // The file may be on a disk that does not answer.
    let mut child =
        tokio::task::spawn_blocking(move || command.spawn().map_err(|e| start_error(&script, &e)))
            .await
            .map_err(|e| e.to_string())??;

    let name = path.rsplit('/').next().unwrap_or(path);
    let output = Arc::new(Mutex::new(Output {
        lines: Vec::new(),
        room: MAX_OUTPUT,
    }));
    // On tasks of their own: a program left in the background keeps
    // printing to a pipe that is read.
    let stdout = child
        .stdout
        .take()
        .map(|out| tokio::spawn(read_lines(out, false, name.to_string(), output.clone())));
    let stderr = child
        .stderr
        .take()
        .map(|err| tokio::spawn(read_lines(err, true, name.to_string(), output.clone())));

    let group = child.id();
    let status = match tokio::time::timeout(limit, child.wait()).await {
        Ok(status) => status.map_err(|e| e.to_string())?,
        Err(_) => {
            // Not waited for yet, so the number is still this process's.
            if let Some(group) = group.and_then(|id| i32::try_from(id).ok()) {
                // SAFETY: a system call on a number, no memory involved.
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
            let _ = child.wait().await;
            return Err(format!(
                "The script '{path}' did not end within {} and was stopped",
                duration(limit)
            ));
        }
    };
    let _ = tokio::time::timeout(OUTPUT_GRACE, async {
        for reader in [stdout, stderr].into_iter().flatten() {
            let _ = reader.await;
        }
    })
    .await;

    use std::os::unix::process::ExitStatusExt;
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    tracing::debug!("Executed external script: {path} - Status: {code}");
    let printed = std::mem::take(&mut output.lock().recover().lines);
    tracing::debug!("Script Output: \r\n{}", printed.join("\r\n"));
    Ok(code)
}

fn duration(d: Duration) -> String {
    match d.as_secs() {
        s if s >= 3600 => format!("{} hours", s / 3600),
        s if s >= 60 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

/// Log each line of `from` (standard output at Debug, standard error at
/// Error, blank ones left out, as the originals do) until it ends.
async fn read_lines(
    mut from: impl AsyncRead + Unpin,
    is_error: bool,
    name: String,
    output: Arc<Mutex<Output>>,
) {
    let mut chunk = vec![0u8; 8192];
    let mut line: Vec<u8> = Vec::new();
    let mut open = true;
    while let Ok(n) = from.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        if !open {
            continue;
        }
        for &byte in &chunk[..n] {
            // `AsyncStreamReader`: `\r`, `\n` or both end a line.
            if byte == b'\n' || byte == b'\r' {
                open = open && take_line(&mut line, is_error, &name, &output);
            } else if line.len() < MAX_LINE {
                line.push(byte);
            }
        }
    }
    if open {
        take_line(&mut line, is_error, &name, &output);
    }
}

/// `false` once there is no room for more.
fn take_line(line: &mut Vec<u8>, is_error: bool, name: &str, output: &Mutex<Output>) -> bool {
    let text = String::from_utf8_lossy(line).into_owned();
    line.clear();
    if text.trim().is_empty() {
        return true;
    }
    let cost = text.len() + LINE_COST;
    {
        let mut output = output.lock().recover();
        if output.room < cost {
            // Said once, by whichever of the two outputs comes first.
            let first = output.room > 0;
            output.room = 0;
            drop(output);
            if first {
                tracing::warn!("{name} prints too much: the rest is not logged");
            }
            return false;
        }
        output.room -= cost;
        output.lines.push(text.clone());
    }
    if is_error {
        tracing::error!("{name}: {text}");
    } else {
        tracing::debug!("{name}: {text}");
    }
    true
}

/// Why a script could not be started: .NET's `Win32Exception`, unless what
/// is missing is the program that runs it, which the system reports as if
/// the script itself were not there.
fn start_error(path: &str, error: &std::io::Error) -> String {
    if error.kind() == ErrorKind::NotFound && Path::new(path).exists() {
        return needs_interpreter(path, interpreter(path).as_deref());
    }
    let text = error.to_string();
    let reason = text.split(" (os error").next().unwrap_or(&text);
    let directory = std::env::current_dir().unwrap_or_default();
    format!(
        "An error occurred trying to start process '{path}' with working directory '{}'. {reason}",
        directory.display()
    )
}

/// The program the script's first line names (`#!/bin/bash`); a carriage
/// return after it is part of the name, as it is for the system.
fn interpreter(path: &str) -> Option<String> {
    use std::io::Read;
    // A named pipe would wait for a writer.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut start = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(256)
        .read_to_end(&mut start)
        .ok()?;
    let line = start.strip_prefix(b"#!")?.split(|b| *b == b'\n').next()?;
    let line = String::from_utf8_lossy(line);
    let name = line
        .trim_start_matches([' ', '\t'])
        .split([' ', '\t'])
        .next()
        .unwrap_or("");
    (!name.is_empty()).then(|| name.to_string())
}

/// Where the programs that run scripts are: a sentence of its own.
pub const FULL_IMAGE: &str = "Unarr's default Docker image has no shell and no interpreter: \
                              use the full image, whose tags end in -full (latest-full)";

fn needs_interpreter(path: &str, interpreter: Option<&str>) -> String {
    match interpreter {
        Some(name) if name.ends_with('\r') => format!(
            "The script '{path}' cannot start: its first line has a Windows line ending. Save it with Unix ones"
        ),
        Some(name) => {
            format!("The script '{path}' cannot start: it needs '{name}', which is not there. {FULL_IMAGE}")
        }
        None => format!(
            "The program '{path}' cannot start: a library it needs to load is not there. {FULL_IMAGE}"
        ),
    }
}

/// The interpreter of the script at `path` when it is not on this system,
/// for the health check; `None` when nothing is known to be missing.
pub fn missing_interpreter(path: &str) -> Option<String> {
    interpreter(path).filter(|name| !Path::new(name.trim_end_matches('\r')).exists())
}

/// One event's run, waiting for its turn.
pub(super) struct Job {
    pub id: i64,
    /// The connection's name, for the log.
    pub name: String,
    pub path: String,
    pub what: &'static str,
    pub variables: Variables,
    pub now: DateTime<Utc>,
}

struct Waiting {
    job: Job,
    since: Instant,
    /// Told whether it went well.
    done: oneshot::Sender<bool>,
}

/// What a connection's script has to do.
#[derive(Default)]
struct Queue {
    waiting: VecDeque<Waiting>,
    /// A task is going through the queue.
    running: bool,
    /// An event gave up waiting: the next ones do not wait at all, until
    /// the queue is empty again.
    overdue: bool,
}

/// The scripts of the connections: one at a time for each connection, its
/// events in the order they came, as the originals' handlers run them.
pub(super) struct Scripts {
    queues: Mutex<HashMap<i64, Arc<Mutex<Queue>>>>,
    pub wait: Duration,
    pub limit: Duration,
}

impl Default for Scripts {
    fn default() -> Scripts {
        Scripts {
            queues: Mutex::new(HashMap::new()),
            wait: WAIT,
            limit: LIMIT,
        }
    }
}

impl Scripts {
    /// Run the script for an event and wait for it, [`WAIT`] at most; past
    /// that it goes on by itself. How it went is recorded when it ends. An
    /// exit code other than 0 is no failure, as for the originals. Gives
    /// `false` when it is known to have failed by the time this returns.
    pub async fn send(&self, statuses: &Statuses, job: Job) -> bool {
        self.queue(statuses, job, true).await
    }

    /// The same for an event a request waits for: it waits for its own
    /// script alone. Behind another event's it goes on at once, and the
    /// script runs in its turn. The original runs the scripts of two
    /// requests side by side, so neither waits for the other's.
    pub async fn send_in_request(&self, statuses: &Statuses, job: Job) {
        self.queue(statuses, job, false).await;
    }

    async fn queue(&self, statuses: &Statuses, job: Job, behind_others: bool) -> bool {
        let queue = self.queues.lock().recover().entry(job.id).or_default().clone();
        let (id, name, what, now) = (job.id, job.name.clone(), job.what, job.now);
        let (done, ended) = oneshot::channel();
        let (full, start, overdue) = {
            let mut q = queue.lock().recover();
            let full = q.waiting.len() >= MAX_WAITING;
            if !full {
                q.waiting.push_back(Waiting {
                    job,
                    since: Instant::now(),
                    done,
                });
            }
            (full, !std::mem::replace(&mut q.running, true), q.overdue)
        };
        if full {
            let error = format!("{MAX_WAITING} events already wait for its script to end");
            statuses.deliver_to(id, &name, what, now, Err(error)).await;
            return false;
        }
        if start {
            tokio::spawn(work(queue.clone(), statuses.clone(), self.limit));
        }
        if overdue || !(start || behind_others) {
            return true;
        }
        let ended = tokio::time::timeout(self.wait, ended).await;
        if ended.is_err() {
            let mut q = queue.lock().recover();
            // Unless it ended in this very moment.
            if q.running {
                q.overdue = true;
                drop(q);
                tracing::warn!(
                    notification = %name,
                    "the script of the {what} notification still runs after {}: going on without waiting for it",
                    duration(self.wait)
                );
            }
        }
        !matches!(ended, Ok(Ok(false)))
    }
}

/// Go through a connection's queue until it is empty.
async fn work(queue: Arc<Mutex<Queue>>, statuses: Statuses, limit: Duration) {
    loop {
        let Waiting { job, since, done } = {
            let mut q = queue.lock().recover();
            match q.waiting.pop_front() {
                Some(next) => next,
                None => {
                    q.running = false;
                    q.overdue = false;
                    return;
                }
            }
        };
        // A panic must not leave the queue marked as running.
        let result = crate::panics::catch(run(&job.path, &job.variables, limit))
            .await
            .unwrap_or_else(|panic| Err(panic.to_string()))
            .map(|_| ());
        let went_well = result.is_ok();
        let now = job.now + chrono::Duration::from_std(since.elapsed()).unwrap_or_default();
        statuses
            .deliver_to(job.id, &job.name, job.what, now, result)
            .await;
        let _ = done.send(went_well);
    }
}
