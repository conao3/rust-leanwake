use crate::error::{Error, Result};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub static DEBUG: AtomicBool = AtomicBool::new(false);

struct ChildGuard(Child, Option<UnixStream>);

impl ChildGuard {
    fn stop(&mut self) {
        self.1.take();
        let _ = self.0.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

const POLL_INTERVAL: Duration = Duration::from_millis(20);

pub struct Finished {
    pub output: Output,
    pub timed_out: bool,
}

pub fn run(command: &mut Command, input: Option<&[u8]>) -> Result<Output> {
    run_inner(command, input, false, None).map(|finished| finished.output)
}

pub fn run_redirected(
    command: &mut Command,
    input: Option<&[u8]>,
    timeout: Option<Duration>,
) -> Result<Finished> {
    run_inner(command, input, true, timeout)
}

fn run_inner(
    command: &mut Command,
    input: Option<&[u8]>,
    redirect_stdout: bool,
    timeout: Option<Duration>,
) -> Result<Finished> {
    if DEBUG.load(Ordering::Relaxed) {
        eprintln!("leanwake: {command:?}");
    }
    let exe = std::env::current_exe()
        .map_err(|e| Error::internal(format!("cannot resolve current executable: {e}")))?;
    let helper = exe
        .parent()
        .ok_or_else(|| {
            Error::internal(format!(
                "executable {} has no parent directory",
                exe.display()
            ))
        })?
        .join("leanwake-supervisor");
    let (control, lifetime) = UnixStream::pair()?;
    let fd = control.as_raw_fd();
    let mut supervised = Command::new(&helper);
    supervised
        .arg("--control-fd")
        .arg(fd.to_string())
        .arg("--")
        .arg(command.get_program())
        .args(command.get_args());
    if let Some(directory) = command.get_current_dir() {
        supervised.current_dir(directory);
    }
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            supervised.env(key, value);
        } else {
            supervised.env_remove(key);
        }
    }
    unsafe {
        supervised.process_group(0).pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if redirect_stdout && libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = ChildGuard(
        supervised
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                Error::internal(format!(
                    "cannot start supervisor {} (leanwake-supervisor must sit next to leanwake): {e}",
                    helper.display()
                ))
            })?,
        Some(lifetime),
    );
    drop(control);
    let mut stdout = child
        .0
        .stdout
        .take()
        .ok_or_else(|| Error::internal("missing child stdout"))?;
    let mut stderr = child
        .0
        .stderr
        .take()
        .ok_or_else(|| Error::internal("missing child stderr"))?;
    std::thread::scope(|scope| {
        let out = scope.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).map(|_| bytes)
        });
        let err = scope.spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes).map(|_| bytes)
        });
        let stdin = child.0.stdin.take();
        let writer = scope.spawn(move || match (stdin, input) {
            (Some(mut stdin), Some(input)) => stdin.write_all(input),
            _ => Ok(()),
        });
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut timed_out = false;
        let status = loop {
            let Some(deadline) = deadline else {
                break child.0.wait();
            };
            match child.0.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() >= deadline => {
                    timed_out = true;
                    child.1.take();
                    break child.0.wait();
                }
                Ok(None) => std::thread::sleep(POLL_INTERVAL),
                Err(error) => break Err(error),
            }
        };
        if status.is_err() {
            child.stop();
        }
        let written = writer
            .join()
            .map_err(|_| Error::internal("stdin writer panicked"))?;
        let status = match written {
            Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
                child.stop();
                Err(error)
            }
            _ => status,
        };
        let stdout = out
            .join()
            .map_err(|_| Error::internal("stdout reader panicked"))??;
        let stderr = err
            .join()
            .map_err(|_| Error::internal("stderr reader panicked"))??;
        if DEBUG.load(Ordering::Relaxed) && !stderr.is_empty() {
            eprint!("{}", String::from_utf8_lossy(&stderr));
        }
        Ok(Finished {
            output: Output {
                status: status?,
                stdout,
                stderr,
            },
            timed_out,
        })
    })
}

pub fn checked(command: &mut Command) -> Result<Vec<u8>> {
    let output = run(command, None)?;
    if !output.status.success() {
        return Err(Error::target(format!(
            "{command:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output.stdout)
}
