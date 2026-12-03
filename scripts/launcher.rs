//! Stable managed entry: select both aliases through the same active record.
use std::{
    env,
    fs::File,
    io::{self, Read},
    process::Command,
};

fn run() -> io::Result<i32> {
    let exe = env::current_exe()?;
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid managed VR installation",
        )
    };
    let bin = exe
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n == "bin"))
        .ok_or_else(invalid)?;
    let root = bin.parent().ok_or_else(invalid)?;
    if !exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| matches!(s, "vr" | "viberemote"))
    {
        return Err(invalid());
    }
    let mut active = String::new();
    File::open(root.join("active"))?
        .take(513)
        .read_to_string(&mut active)?;
    let version = active.lines().next().ok_or_else(invalid)?;
    if active.len() > 512
        || version.len() > 128
        || !version.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || version.ends_with('.')
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
    {
        return Err(invalid());
    }
    let mut child = Command::new(
        root.join("versions")
            .join(version)
            .join(exe.file_name().ok_or_else(invalid)?),
    );
    child.args(env::args_os().skip(1));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(child.exec())
    }
    #[cfg(windows)]
    {
        Ok(child.status()?.code().unwrap_or(1))
    }
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("VR launcher: {err}");
            std::process::exit(1);
        }
    }
}
