//! Only called after a durable Git intent. Never surface subprocess stderr or URLs.
use crate::error::{Error, ErrorCode, Result};
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};
use wait_timeout::ChildExt;
fn capture(mut reader: impl Read) -> std::io::Result<(Vec<u8>, bool)> {
    let mut result = Vec::new();
    let mut overflow = false;
    let mut buffer = [0; 8192];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let keep = n.min((1024usize * 1024).saturating_sub(result.len()));
        result.extend_from_slice(&buffer[..keep]);
        overflow |= keep < n;
    }
    Ok((result, overflow))
}
pub fn run(
    root: &Path,
    args: &[&str],
    extra: &[(String, String)],
    input: Option<&str>,
) -> Result<String> {
    let managed = extra.iter().any(|(key, _)| key == "GIT_CONFIG_COUNT");
    let mut command = if managed {
        #[cfg(all(feature = "test-hooks", debug_assertions))]
        let git = std::env::var_os("VR_TEST_GITHUB_GIT").unwrap_or_else(|| "/usr/bin/git".into());
        #[cfg(not(all(feature = "test-hooks", debug_assertions)))]
        let git = "/usr/bin/git";
        Command::new(git)
    } else {
        Command::new("git")
    };
    if managed {
        // Managed GitHub routes must not inherit Git/curl tracing, credential
        // variables, .netrc, TLS overrides or proxy configuration.
        command
            .env_clear()
            .env("HOME", "/dev/null")
            .env("NETRC", "/dev/null")
            .env("PATH", "/usr/bin:/bin");
    }
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    for key in [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "SSH_ASKPASS",
        "SSH_ASKPASS_REQUIRE",
    ] {
        command.env_remove(key);
    }
    command
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "gc.auto=0",
            "-c",
            "core.fsync=all",
            "-c",
            "core.fsyncMethod=fsync",
            "-c",
            "maintenance.auto=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "credential.interactive=false",
            "-c",
            "http.sslVerify=true",
            "-c",
            "http.followRedirects=false",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.file.allow=always",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "protocol.ssh.allow=always",
            "-c",
            "fetch.writeCommitGraph=false",
        ])
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ASKPASS", "/bin/false")
        .env("SSH_ASKPASS", "/bin/false")
        .env("GCM_INTERACTIVE", "Never")
        .env(
            "GIT_SSH_COMMAND",
            "ssh -F /dev/null -oBatchMode=yes -oStrictHostKeyChecking=yes",
        )
        .env("GIT_SSH_VARIANT", "ssh")
        .env("LC_ALL", "C")
        .envs(extra.iter().map(|(k, v)| (k, v)));
    bounded(command, input, Duration::from_secs(60))
}

pub(super) fn private_output(
    command: Command,
    input: Option<&str>,
    message: &str,
) -> Result<String> {
    bounded(command, input, Duration::from_secs(15)).map_err(|_| Error::blocked(message))
}

fn bounded(mut command: Command, input: Option<&str>, limit: Duration) -> Result<String> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        let parent = std::process::id();
        // Only async-signal-safe libc calls between fork and exec. Direct Git dies with
        // the coordinator; pending still blocks writes if remote helpers outlive it.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    libc::_exit(87);
                }
                Ok(())
            });
        }
    }
    let mut child = command
        .spawn()
        .map_err(|e| Error::io("Start controlled Git", &e))?;
    #[cfg(target_os = "linux")]
    let pid = child.id();
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    let out = thread::spawn(move || capture(stdout));
    let err = thread::spawn(move || capture(stderr));
    let writer = input.map(|text| {
        let bytes = text.as_bytes().to_vec();
        let mut pipe = child.stdin.take().expect("stdin");
        thread::spawn(move || pipe.write_all(&bytes))
    });
    let waited = child.wait_timeout(limit);
    let timeout = !matches!(waited, Ok(Some(_)));
    #[cfg(target_os = "linux")]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    if timeout {
        let _ = child.kill();
        let _ = child.wait();
    }
    let out = out.join();
    let err = err.join();
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    if timeout {
        return Err(Error::new(
            ErrorCode::Timeout,
            "Controlled Git timed out; operation outcome requires reconciliation",
        ));
    }
    if !waited
        .map_err(|e| Error::io("Wait for controlled Git", &e))?
        .expect("finished")
        .success()
    {
        return Err(Error::new(ErrorCode::GitFailed, "Controlled Git failed; stderr withheld. Local or remote effects may exist; inspect the journal before acknowledging"));
    }
    let (bytes, overflow) = out
        .map_err(|_| Error::new(ErrorCode::GitFailed, "Capture failed"))?
        .map_err(|e| Error::io("Capture Git", &e))?;
    let (_, stderr_overflow) = err
        .map_err(|_| Error::new(ErrorCode::GitFailed, "Capture failed"))?
        .map_err(|e| Error::io("Capture Git", &e))?;
    if overflow || stderr_overflow {
        return Err(Error::new(
            ErrorCode::GitFailed,
            "Controlled Git output exceeded limit; outcome may already have taken effect",
        ));
    }
    String::from_utf8(bytes)
        .map(|s| s.trim_end().to_owned())
        .map_err(|_| Error::new(ErrorCode::GitFailed, "Invalid Git output"))
}
