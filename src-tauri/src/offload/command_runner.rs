//! Bounded execution for read-only platform probes.
//!
//! Health probes call executables directly (never through a shell). A child is
//! always reaped; on timeout it is killed and then waited, while stdout/stderr
//! are drained concurrently so a verbose probe cannot deadlock on a full pipe.

use std::io::Read;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub enum CommandError {
    Io(std::io::Error),
    TimedOut,
    ReaderPanicked,
}

impl From<std::io::Error> for CommandError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Read a pipe to EOF while keeping at most `limit` bytes. The pipe is always
/// drained — stopping early would block the child on a full pipe — but anything
/// past the limit is discarded instead of accumulated. A media decoder can emit
/// one stderr line per damaged macroblock, so "read it all" is not a bound.
fn read_capped(mut source: impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let read = source.read(&mut chunk)?;
        if read == 0 {
            return Ok(kept);
        }
        if kept.len() < limit {
            let room = limit - kept.len();
            kept.extend_from_slice(&chunk[..read.min(room)]);
        }
    }
}

/// Default ceiling per pipe for `output_with_timeout` so a misbehaving probe
/// cannot exhaust memory.
pub const DEFAULT_PROBE_OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

/// Run one directly-addressed executable for at most `timeout`, with bounded
/// stdout/stderr retention.
pub fn output_with_timeout(
    command: &mut Command,
    timeout: Duration,
) -> Result<CommandOutput, CommandError> {
    output_with_limits(
        command,
        timeout,
        DEFAULT_PROBE_OUTPUT_LIMIT,
        DEFAULT_PROBE_OUTPUT_LIMIT,
    )
}

/// `output_with_timeout` with explicit ceilings on how much of each pipe is
/// retained. The platform probes need no ceiling; anything that runs a decoder
/// does.
pub fn output_with_limits(
    command: &mut Command,
    timeout: Duration,
    max_stdout: usize,
    max_stderr: usize,
) -> Result<CommandOutput, CommandError> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| {
        CommandError::Io(std::io::Error::other("child stdout pipe was not created"))
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        CommandError::Io(std::io::Error::other("child stderr pipe was not created"))
    })?;
    let stdout_reader = thread::spawn(move || read_capped(stdout, max_stdout));
    let stderr_reader = thread::spawn(move || read_capped(stderr, max_stderr));

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= timeout {
            // Kill and reap the child process immediately. Do not block
            // indefinitely on reader threads if a grandchild inherited the pipe:
            // wait briefly for normal EOF, then detach on timeout.
            let _ = child.kill();
            let _ = child.wait();
            let join_deadline = Instant::now() + Duration::from_millis(200);
            while (!stdout_reader.is_finished() || !stderr_reader.is_finished())
                && Instant::now() < join_deadline
            {
                thread::sleep(Duration::from_millis(5));
            }
            if stdout_reader.is_finished() {
                let _ = stdout_reader.join();
            }
            if stderr_reader.is_finished() {
                let _ = stderr_reader.join();
            }
            return Err(CommandError::TimedOut);
        }
        thread::sleep(Duration::from_millis(10));
    };

    let stdout = stdout_reader
        .join()
        .map_err(|_| CommandError::ReaderPanicked)??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| CommandError::ReaderPanicked)??;
    Ok(CommandOutput {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Nothing in this module is platform-specific, but every test here used to
    // be: each one named a POSIX path, so all three were `#[cfg(unix)]` and
    // Windows compiled the module down to nothing. Timeout and reaping — the
    // whole reason this code exists — were therefore unverified on a platform
    // ProofCat ships. The probe binary is chosen per platform so the assertions
    // themselves stay shared and cannot drift apart.

    #[cfg(unix)]
    fn prints_ready() -> Command {
        let mut command = Command::new("/usr/bin/printf");
        command.arg("ready");
        command
    }

    #[cfg(windows)]
    fn prints_ready() -> Command {
        let mut command = Command::new("cmd");
        command.args(["/C", "echo ready"]);
        command
    }

    #[cfg(unix)]
    fn writes_far_past_any_ceiling() -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "yes ProofCat | head -c 200000"]);
        command
    }

    #[cfg(windows)]
    fn writes_far_past_any_ceiling() -> Command {
        let mut command = Command::new("cmd");
        command.args(["/C", "for /L %i in (1,1,12000) do @echo ProofCat"]);
        command
    }

    // Spawned directly rather than through a shell. A shell wrapper would be
    // the process that gets killed while the real sleeper kept the pipe open,
    // and the reader threads would then block on a join that never returns —
    // the test would hang instead of reporting.
    #[cfg(unix)]
    fn sleeps_past_the_deadline() -> Command {
        let mut command = Command::new("/bin/sleep");
        command.arg("5");
        command
    }

    #[cfg(windows)]
    fn sleeps_past_the_deadline() -> Command {
        let mut command = Command::new("ping");
        command.args(["-n", "6", "127.0.0.1"]);
        command
    }

    #[test]
    fn returns_output_from_a_finished_probe() {
        let output = output_with_timeout(&mut prints_ready(), Duration::from_secs(1)).unwrap();
        assert!(output.status.success());
        // Windows `echo` appends a line ending and POSIX `printf` does not.
        // What is being tested is that the bytes arrive, not how the platform
        // terminates them.
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim_end(), "ready");
    }

    #[test]
    fn a_loud_child_is_drained_but_only_its_first_bytes_are_kept() {
        // The child writes far more than the ceiling and must still exit on its
        // own: a reader that stopped reading would block it on a full pipe.
        let output = output_with_limits(
            &mut writes_far_past_any_ceiling(),
            Duration::from_secs(30),
            1024,
            1024,
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 1024);
    }

    #[test]
    fn kills_and_reaps_a_probe_at_the_deadline() {
        let started = Instant::now();
        let result =
            output_with_timeout(&mut sleeps_past_the_deadline(), Duration::from_millis(50));
        assert!(matches!(result, Err(CommandError::TimedOut)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
