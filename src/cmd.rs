//! One place for external programs: timeouts, cancellation, safe arguments, Git overrides, readable errors.

use std::{
    ffi::{OsStr, OsString},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command as StdCommand, ExitStatus, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const LONG_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Default)]
pub struct RunOpts {
    pub timeout: Option<Duration>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub cwd: Option<PathBuf>,
    pub git: bool,
}

/// External command that always runs through the shared helper.
pub struct Command {
    inner: StdCommand,
}

impl Command {
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self { inner: StdCommand::new(program) }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        if let Ok(arg) = safe_arg(arg.as_ref()) {
            self.inner.arg(arg);
        }
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for arg in args {
            self.arg(arg);
        }
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.inner.current_dir(dir);
        self
    }

    #[allow(dead_code)]
    pub fn env(&mut self, key: impl AsRef<OsStr>, val: impl AsRef<OsStr>) -> &mut Self {
        self.inner.env(key, val);
        self
    }

    pub fn stdin(&mut self, cfg: Stdio) -> &mut Self {
        self.inner.stdin(cfg);
        self
    }

    pub fn stdout(&mut self, cfg: Stdio) -> &mut Self {
        self.inner.stdout(cfg);
        self
    }

    pub fn stderr(&mut self, cfg: Stdio) -> &mut Self {
        self.inner.stderr(cfg);
        self
    }

    pub fn output(&mut self) -> io::Result<Output> {
        let opts = opts_for(&self.inner);
        output(&mut self.inner, &opts).map_err(io::Error::other)
    }

    pub fn status(&mut self) -> io::Result<ExitStatus> {
        self.output().map(|out| out.status)
    }

    pub fn spawn(&mut self) -> io::Result<Child> {
        self.inner.spawn()
    }

    pub fn get_program(&self) -> &OsStr {
        self.inner.get_program()
    }

    #[cfg(test)]
    pub fn get_args(&self) -> std::process::CommandArgs<'_> {
        self.inner.get_args()
    }
}

pub fn git() -> Command {
    let mut cmd = Command::new("git");
    apply_git_overrides(&mut cmd.inner);
    cmd
}

fn apply_git_overrides(cmd: &mut StdCommand) {
    cmd.args([
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.pager=cat",
        "-c",
        "core.editor=true",
        "-c",
        "sequence.editor=true",
        "-c",
        "diff.external=",
    ]);
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
}

/// Rejects arguments that contain a NUL byte. Paths that start with `-` stay intact
/// so callers can pass them after `--`.
pub fn safe_arg(arg: &OsStr) -> Result<&OsStr, String> {
    if arg.as_encoded_bytes().contains(&0) {
        return Err("A command argument contains a NUL byte".into());
    }
    Ok(arg)
}

fn opts_for(cmd: &StdCommand) -> RunOpts {
    let name = Path::new(cmd.get_program())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let long = matches!(
        name,
        "tar" | "bsdtar" | "zip" | "unzip" | "7z" | "7za" | "ffmpeg" | "ffprobe" | "unsquashfs" | "pdftoppm" | "ffmpegthumbnailer"
    );
    RunOpts {
        timeout: Some(if long { LONG_TIMEOUT } else { DEFAULT_TIMEOUT }),
        ..Default::default()
    }
}

pub fn output(cmd: &mut StdCommand, opts: &RunOpts) -> Result<Output, String> {
    if opts.git {
        apply_git_overrides(cmd);
    }
    if let Some(dir) = &opts.cwd {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start {}: {e}", program_name(cmd)))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_thread = stdout.map(|mut pipe| thread::spawn(move || read_pipe(&mut pipe)));
    let err_thread = stderr.map(|mut pipe| thread::spawn(move || read_pipe(&mut pipe)));
    let timeout = opts.timeout;
    let start = Instant::now();
    loop {
        if opts.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = join_pipe(out_thread);
            let _ = join_pipe(err_thread);
            return Err(format!("{} was cancelled", program_name(cmd)));
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = join_pipe(out_thread);
                let stderr = join_pipe(err_thread);
                return Ok(Output { status, stdout, stderr });
            }
            Ok(None) if timeout.is_some_and(|limit| start.elapsed() >= limit) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = join_pipe(out_thread);
                let _ = join_pipe(err_thread);
                let secs = timeout.map(|d| d.as_secs()).unwrap_or(0);
                return Err(format!("{} timed out after {secs}s", program_name(cmd)));
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("{} failed: {e}", program_name(cmd))),
        }
    }
}

fn read_pipe(pipe: &mut impl Read) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = pipe.read_to_end(&mut buf);
    buf
}

fn join_pipe(handle: Option<thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle.and_then(|h| h.join().ok()).unwrap_or_default()
}

#[cfg(test)]
pub fn run(cmd: &mut StdCommand) -> Result<(), String> {
    run_with(cmd, &RunOpts { timeout: Some(DEFAULT_TIMEOUT), ..Default::default() })
}

#[cfg(test)]
pub fn run_with(cmd: &mut StdCommand, opts: &RunOpts) -> Result<(), String> {
    let out = output(cmd, opts)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(readable_error(cmd, &out))
    }
}

#[allow(dead_code)]
pub fn stdout(cmd: &mut StdCommand) -> Result<String, String> {
    let out = output(cmd, &RunOpts { timeout: Some(DEFAULT_TIMEOUT), ..Default::default() })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(readable_error(cmd, &out))
    }
}

#[allow(dead_code)]
pub fn spawn(cmd: &mut StdCommand) -> Result<(), String> {
    cmd.spawn().map(|_| ()).map_err(|e| format!("Couldn't start {}: {e}", program_name(cmd)))
}

fn program_name(cmd: &StdCommand) -> String {
    Path::new(cmd.get_program()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "command".into())
}

fn readable_error(cmd: &StdCommand, out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("command failed");
    format!("{}: {line}", program_name(cmd))
}

#[allow(dead_code)]
pub fn args_os(args: &[OsString]) -> Result<Vec<&OsStr>, String> {
    args.iter().map(|a| safe_arg(a)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_and_readable_errors() {
        let mut cmd = StdCommand::new("sleep");
        cmd.arg("2");
        let err = run_with(&mut cmd, &RunOpts { timeout: Some(Duration::from_millis(80)), ..Default::default() }).unwrap_err();
        assert!(err.contains("timed out"), "{err}");

        let mut missing = StdCommand::new("kfiles-no-such-command");
        let err = run(&mut missing).unwrap_err();
        assert!(err.contains("Couldn't start"), "{err}");
    }

    #[test]
    fn git_helper_sets_readonly_overrides() {
        let cmd = git();
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.windows(2).any(|w| w[0] == "-c" && w[1] == "core.fsmonitor=false"));
        assert!(args.windows(2).any(|w| w[0] == "-c" && w[1] == "core.hooksPath=/dev/null"));
    }

    #[test]
    fn wrapper_reports_a_missing_program() {
        let err = Command::new("kfiles-no-such-command").output().unwrap_err();
        assert!(err.to_string().contains("Couldn't start"), "{err}");
    }
}
