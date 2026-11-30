// Small shared helpers: clock, string clipping, process re-exec.

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Truncates to at most `max` bytes on a char boundary.
pub fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Truncates with a marker noting how much was cut.
pub fn clip_note(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let cut = s.len() - max;
    format!("{}\n…[truncated {cut} bytes]", clip(&s, max))
}

/// Replaces this process with a fresh run of the same command line (same cwd, env, args). On Unix this is
/// `exec`: same PID, so tmux/systemd/terminals keep tracking it. argv[0] is preferred over `current_exe` so a
/// binary rebuilt in place since startup is picked up (Linux reports the old inode as "(deleted)").
/// Returns only on failure.
pub fn reexec() -> std::io::Error {
    let mut args = std::env::args_os();
    let argv0 = args.next().unwrap_or_default();
    let exe = if std::path::Path::new(&argv0).components().count() > 1 {
        std::path::PathBuf::from(&argv0)
    } else {
        match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return e,
        }
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.exec()
    }
    #[cfg(windows)]
    {
        // No exec on Windows: start the successor (it retries binding the port) and exit.
        match cmd.spawn() {
            Ok(_) => std::process::exit(0),
            Err(e) => e,
        }
    }
}
