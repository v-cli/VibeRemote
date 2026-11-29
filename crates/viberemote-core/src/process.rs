//! Bounded, non-interactive, read-only Git probes. No network commands exposed.
use crate::error::{Error, ErrorCode, Result};
use std::{
    env,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};
use wait_timeout::ChildExt;

const LIMIT: usize = 1024 * 1024;

fn capture(mut stream: impl Read) -> std::io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    let mut truncated = false;
    let mut buffer = [0u8; 8192];
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let keep = count.min(LIMIT.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&buffer[..keep]);
        truncated |= keep < count;
    }
    Ok((bytes, truncated))
}

pub fn git_probe(root: Option<&Path>, args: &[&str]) -> Result<String> {
    git_probe_exact(root, args).map(|s| s.trim_end_matches(['\r', '\n']).to_owned())
}

pub fn git_probe_exact(root: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    // Read-only review must not start pagers, fsmonitor hooks or refresh the index.
    command.args([
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
        "-c",
        "core.hooksPath=/dev/null",
    ]);
    // Inherited GIT_DIR/WORK_TREE/CONFIG_COUNT/TRACE could redirect a probe or leak data.
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(root) = root {
        command.arg("-C").arg(root);
    }
    let mut child = command.args(args).spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Error::new(
                ErrorCode::DependencyMissing,
                "System git is not installed or not on PATH",
            )
        } else {
            Error::io("Start git", &e)
        }
    })?;
    // Drain both pipes concurrently so an output limit does not deadlock the child.
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let output = thread::spawn(move || capture(stdout));
    let errors = thread::spawn(move || capture(stderr));
    let waited = child.wait_timeout(Duration::from_secs(10));
    let timed_out = !matches!(waited, Ok(Some(_)));
    if timed_out {
        let _ = child.kill();
        let _ = child.wait();
    }
    let output = output.join();
    let errors = errors.join();
    if timed_out {
        return Err(Error::new(
            ErrorCode::Timeout,
            "Read-only git probe timed out",
        ));
    }
    let status = waited
        .map_err(|e| Error::io("Wait for git", &e))?
        .expect("completed process");
    if !status.success() {
        return Err(Error::new(
            ErrorCode::GitFailed,
            "Git repository validation failed; verify the repository with system git",
        ));
    }
    let (bytes, truncated) = output
        .map_err(|_| Error::new(ErrorCode::GitFailed, "Git output capture failed"))?
        .map_err(|e| Error::io("Read git output", &e))?;
    let (_, stderr_truncated) = errors
        .map_err(|_| Error::new(ErrorCode::GitFailed, "Git error capture failed"))?
        .map_err(|e| Error::io("Read git errors", &e))?;
    if truncated || stderr_truncated {
        return Err(Error::new(
            ErrorCode::GitFailed,
            "Git probe exceeded its output limit",
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        Error::new(
            ErrorCode::UnsupportedRepository,
            "Non-UTF-8 Git paths are not supported",
        )
    })
}
