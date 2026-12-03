//! Run a trusted, embedded installer without loading business state.
use crate::cli::UpdateArgs;
use serde_json::Value;
use std::{
    env,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};
use viberemote_core::error::{Error, ErrorCode, Result};

fn helper() -> String {
    // Python and JSON string quoting agree for this UTF-8 source. Send it via
    // stdin so the Windows process command-line limit never truncates it.
    let verifier =
        serde_json::to_string(include_str!("../scripts/release.py")).expect("string serialization");
    let online =
        serde_json::to_string(include_str!("../scripts/online.py")).expect("string serialization");
    format!("import sys, types\ndef load(name, src):\n mod = types.ModuleType(name)\n sys.modules[name] = mod\n exec(src, mod.__dict__)\nload('release', {verifier})\nload('online', {online})\n{}", include_str!("../scripts/managed.py"))
}

fn python() -> Result<PathBuf> {
    let cwd = env::current_dir().and_then(|p| p.canonicalize()).ok();
    let name = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute() && p.canonicalize().is_ok_and(|p| Some(p) != cwd))
        .map(|p| p.join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            Error::new(
                ErrorCode::DependencyMissing,
                "Trusted Python 3.9+ required on PATH",
            )
        })
}

pub(crate) fn execute(args: &UpdateArgs) -> Result<Value> {
    if !cfg!(any(
        all(
            target_os = "linux",
            target_arch = "x86_64",
            target_env = "gnu"
        ),
        all(windows, target_arch = "x86_64", target_env = "msvc")
    )) {
        return Err(Error::new(
            ErrorCode::FeatureUnavailable,
            "No managed installer for this target",
        ));
    }
    let fail = |message| Error::new(ErrorCode::ManagedUpdateRefused, message);
    let absolute =
        |path| std::path::absolute(path).map_err(|e| Error::io("Resolve update path", &e));
    let (operation, root, running) = if let Some(root) = &args.install_root {
        ("install", absolute(root)?, None)
    } else {
        let exe = env::current_exe().map_err(|e| Error::io("Resolve current executable", &e))?;
        let root = exe
            .parent()
            .filter(|dir| {
                dir.file_name()
                    .is_some_and(|v| v == crate::protocol::TOOL_VERSION)
            })
            .and_then(|dir| dir.parent())
            .filter(|dir| dir.file_name().is_some_and(|v| v == "versions"))
            .and_then(|dir| dir.parent())
            .ok_or_else(|| {
                fail("Not a managed VR installation; use the original installation method")
            })?
            .to_path_buf();
        (
            if args.rollback {
                "rollback"
            } else if args.online {
                "online"
            } else {
                "upgrade"
            },
            root,
            Some(exe),
        )
    };
    let mut child = Command::new(python()?);
    child
        .args(["-I", "-", operation])
        .arg("--root")
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if args.rehearsal {
        child.arg("--rehearsal");
    }
    if let Some(exe) = running {
        child.arg("--running").arg(exe);
    }
    if let Some(path) = &args.from {
        child
            .arg("--bundle")
            .arg(absolute(path)?)
            .arg("--version")
            .arg(args.to.as_deref().expect("clap requires --to"))
            .arg("--commit")
            .arg(args.commit.as_deref().expect("clap requires --commit"));
    }
    let mut process = child
        .spawn()
        .map_err(|e| Error::io("Start managed installer", &e))?;
    let sent = process
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(helper().as_bytes());
    let output = process
        .wait_with_output()
        .map_err(|e| Error::io("Wait for managed installer", &e))?;
    sent.map_err(|e| Error::io("Send embedded managed installer", &e))?;
    if output.status.code() == Some(75) {
        return Err(Error::new(
            ErrorCode::UpdateUnavailable,
            "Could not reach the official VR release source",
        ));
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().last().unwrap_or_default();
        let reason: String = reason
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        return Err(Error::new(
            ErrorCode::ManagedUpdateRefused,
            format!("Managed VR operation failed: {reason}"),
        ));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| fail("Invalid managed helper response"))?;
    if value["operation"] != operation
        || value["rehearsal"] != args.rehearsal
        || !value["activeVersion"]
            .as_str()
            .is_some_and(|s| semver::Version::parse(s).is_ok())
    {
        return Err(fail("Invalid managed helper response"));
    }
    Ok(value)
}
