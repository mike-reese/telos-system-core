//! One child process: its input on stdin, its output line by line, and a time limit.
//!
//! The child runs in its own process group, so a time limit stops the tool and every process it
//! started.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const GRACE: Duration = Duration::from_secs(5);
const STDERR_TAIL: usize = 500;

/// How a child ended.
pub struct Finished {
    pub code: Option<i32>,
    pub stderr_tail: String,
    pub timed_out: bool,
}

fn signal_group(pid: u32, signal: i32) {
    // The child leads its own process group; a negative pid names the whole group.
    unsafe {
        libc::kill(-(pid as i32), signal);
    }
}

/// A command for a child process. Its stdin and stdout are its own, never this process's: this
/// process's stdout carries the records. A caller that reads the child's stdout sets it again.
#[allow(clippy::disallowed_methods)]
pub fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    command
}

/// Run `command` with `input` on stdin. Each line of stdout goes to `on_line` as it comes.
pub fn run_streaming(
    mut command: Command,
    input: &str,
    time_limit: Duration,
    mut on_line: impl FnMut(&str),
) -> std::io::Result<Finished> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command.spawn()?;
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("piped stdin");
    let text = input.to_string();
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(text.as_bytes());
    });
    let mut stderr = child.stderr.take().expect("piped stderr");
    let errors = thread::spawn(move || {
        let mut all = String::new();
        let _ = stderr.read_to_string(&mut all);
        all
    });
    let (done, ended) = mpsc::channel::<()>();
    let watchdog = thread::spawn(move || {
        if ended.recv_timeout(time_limit).is_err() {
            signal_group(pid, libc::SIGTERM);
            if ended.recv_timeout(GRACE).is_err() {
                signal_group(pid, libc::SIGKILL);
            }
            return true;
        }
        false
    });
    let stdout = child.stdout.take().expect("piped stdout");
    for line in BufReader::new(stdout).lines() {
        match line {
            Ok(line) if !line.is_empty() => on_line(&line),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let status = child.wait()?;
    let _ = done.send(());
    let timed_out = watchdog.join().unwrap_or(false);
    let _ = writer.join();
    let all = errors.join().unwrap_or_default();
    let tail: String = {
        let trimmed = all.trim();
        let skip = trimmed.chars().count().saturating_sub(STDERR_TAIL);
        trimmed.chars().skip(skip).collect()
    };
    Ok(Finished {
        code: status.code(),
        stderr_tail: tail,
        timed_out,
    })
}
