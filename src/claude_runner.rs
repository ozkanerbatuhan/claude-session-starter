//! Claude CLI subprocess management.
//!
//! Runs `claude` commands via `std::process::Command` with
//! `CREATE_NO_WINDOW` on Windows to prevent console flash.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

const USAGE_TIMEOUT: Duration = Duration::from_secs(60);
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(300);
const OUTPUT_COLLECT_TIMEOUT: Duration = Duration::from_secs(2);

pub struct ClaudeRunner {
    pub claude_path: String,
}

impl ClaudeRunner {
    pub fn new(claude_path: &str) -> Self {
        Self {
            claude_path: claude_path.to_string(),
        }
    }

    /// Run `claude -p "/usage"` and return stdout.
    pub fn check_usage(&self) -> Result<String, String> {
        self.run_command(&["-p", "/usage"], USAGE_TIMEOUT)
    }

    /// Run `claude --model <model> -p "<message>"` and return stdout.
    pub fn send_message(&self, model: &str, message: &str) -> Result<String, String> {
        self.run_command(&["--model", model, "-p", message], MESSAGE_TIMEOUT)
    }

    fn run_command(&self, args: &[&str], timeout: Duration) -> Result<String, String> {
        let mut cmd = self.command(args);

        // Suppress console window on Windows
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        // Never let the child wait for terminal input, and drain both output
        // pipes concurrently so a chatty child cannot deadlock on a full pipe.
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| {
            format!("Could not run Claude: {}\nPath: {}", e, self.claude_path)
        })?;

        let (sender, receiver) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            spawn_output_reader(stdout, true, sender.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_output_reader(stderr, false, sender);
        }

        let deadline = Instant::now() + timeout;
        let (status, timed_out) = loop {
            match child.try_wait() {
                Ok(Some(status)) => break (status, false),
                Ok(None) => {
                    let now = Instant::now();
                    if now >= deadline {
                        // Kill and reap the child so a hung CLI cannot block
                        // the scheduler thread (or linger as a zombie).
                        let _ = child.kill();
                        match child.wait() {
                            Ok(status) => break (status, true),
                            Err(e) => {
                                return Err(format!(
                                    "Claude command timed out after {:?} and could not be reaped: {}",
                                    timeout, e
                                ));
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(50).min(deadline - now));
                }
                Err(e) => return Err(format!("Could not wait for Claude: {}", e)),
            }
        };

        // The child has exited (or been killed). Give the reader threads a
        // short grace period to deliver buffered output, but do not block
        // forever if a grandchild inherited and still holds a pipe open.
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let collect_deadline = Instant::now() + OUTPUT_COLLECT_TIMEOUT;
        for _ in 0..2 {
            let Some(remaining) = collect_deadline.checked_duration_since(Instant::now())
            else {
                break;
            };
            match receiver.recv_timeout(remaining) {
                Ok((true, bytes)) => stdout = bytes,
                Ok((false, bytes)) => stderr = bytes,
                Err(_) => break,
            }
        }

        let stdout = String::from_utf8_lossy(&stdout).into_owned();
        let stderr = String::from_utf8_lossy(&stderr).into_owned();

        if timed_out {
            Err(format!(
                "Claude command timed out after {:?} and was killed: {}{}",
                timeout, stdout, stderr
            ))
        } else if status.success() {
            Ok(stdout)
        } else {
            Err(format!(
                "Claude hata (exit {}): {}{}",
                status, stdout, stderr
            ))
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        #[cfg(not(windows))]
        {
            if should_run_via_login_shell(&self.claude_path) {
                let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
                let mut cmd = Command::new(shell);
                cmd.arg("-lc")
                    .arg(format!("exec {} \"$@\"", shell_quote(&self.claude_path)))
                    .arg("claude-timer-reset")
                    .args(args);
                return cmd;
            }
        }

        let mut cmd = Command::new(&self.claude_path);
        cmd.args(args);
        cmd
    }
}

#[cfg(not(windows))]
fn should_run_via_login_shell(program: &str) -> bool {
    !Path::new(program).is_absolute() && !program.contains('/')
}

#[cfg(not(windows))]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn spawn_output_reader<R>(mut pipe: R, is_stdout: bool, sender: Sender<(bool, Vec<u8>)>)
where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        let _ = sender.send((is_stdout, bytes));
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn run_script(script: &str, timeout: Duration) -> Result<String, String> {
        ClaudeRunner::new("/bin/sh").run_command(&["-c", script], timeout)
    }

    #[test]
    fn hung_command_is_killed_at_the_timeout() {
        let started = Instant::now();
        let error = run_script("sleep 30", Duration::from_millis(200))
            .expect_err("a hung command must time out");

        assert!(error.contains("timed out"), "unexpected error: {error}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout took too long: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn stdin_is_null_so_a_reading_command_gets_eof() {
        let started = Instant::now();
        let output = run_script("cat", Duration::from_secs(5))
            .expect("cat with null stdin should exit immediately");

        assert_eq!(output, "");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn stdout_is_returned_and_stderr_is_kept_on_failure() {
        let output = run_script("echo out; echo err >&2", Duration::from_secs(5))
            .expect("successful command");
        assert_eq!(output, "out\n");

        let error = run_script("echo out; echo err >&2; exit 3", Duration::from_secs(5))
            .expect_err("non-zero exit must be an error");
        assert!(error.contains("out"), "stdout missing: {error}");
        assert!(error.contains("err"), "stderr missing: {error}");
    }

    #[test]
    fn large_output_does_not_deadlock_on_a_full_pipe() {
        let output = run_script(
            "head -c 200000 /dev/zero | tr '\\0' 'x'",
            Duration::from_secs(10),
        )
        .expect("large output should be drained");

        assert_eq!(output.len(), 200_000);
    }
}
