use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};

static STOPPED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_: libc::c_int) {
    STOPPED.store(true, Ordering::Relaxed);
}

fn install_signal_handlers() -> io::Result<()> {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handle_signal as *const () as libc::sighandler_t;
        action.sa_flags = 0;
        if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

struct Group {
    child: Child,
    pgid: libc::pid_t,
    status: Option<ExitStatus>,
    stopped: bool,
}

impl Group {
    fn new(child: Child) -> Self {
        let pgid = child.id() as libc::pid_t;
        Self {
            child,
            pgid,
            status: None,
            stopped: false,
        }
    }

    fn kill_group(&self) -> io::Result<()> {
        if unsafe { libc::kill(-self.pgid, libc::SIGKILL) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        Ok(())
    }

    fn stop(&mut self) -> io::Result<ExitStatus> {
        if self.stopped {
            return match self.status {
                Some(status) => Ok(status),
                None => self.child.wait(),
            };
        }
        // Reap an already-exited leader before signaling the process group; macOS returns EPERM
        // when kill(-pgid, SIGKILL) targets a process group whose leader is an unreaped zombie.
        if self.status.is_none() {
            self.status = self.child.try_wait()?;
        }
        if let Err(error) = self.kill_group() {
            match (error.raw_os_error(), self.status) {
                (Some(libc::EPERM), None) => {
                    let Some(status) = self.child.try_wait()? else {
                        return Err(error);
                    };
                    self.status = Some(status);
                    self.kill_group()?;
                }
                _ => return Err(error),
            }
        }
        let status = match self.status {
            Some(status) => status,
            None => {
                let status = self.child.wait()?;
                self.status = Some(status);
                status
            }
        };
        self.stopped = true;
        Ok(status)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn supervise() -> io::Result<ExitStatus> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected --control-fd FD -- PROGRAM [ARG ...]",
        )
    };
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--control-fd")) {
        return Err(invalid());
    }
    let fd = args
        .next()
        .and_then(|arg| arg.to_str().and_then(|s| s.parse::<i32>().ok()))
        .filter(|fd| *fd >= 3)
        .ok_or_else(invalid)?;
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--")) {
        return Err(invalid());
    }
    let program = args.next().ok_or_else(invalid)?;
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let control = unsafe { OwnedFd::from_raw_fd(fd) };
    install_signal_handlers()?;
    let mut group = Group::new(Command::new(program).args(args).process_group(0).spawn()?);
    loop {
        if STOPPED.load(Ordering::Relaxed) {
            return group.stop();
        }
        if let Some(status) = group.child.try_wait()? {
            group.status = Some(status);
            return group.stop();
        }
        let mut poll = libc::pollfd {
            fd: control.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut poll, 1, 50) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if result > 0 {
            let mut byte = 0u8;
            let read = unsafe { libc::read(control.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) };
            if read == 0 {
                return group.stop();
            }
            if read < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected supervisor control data",
            ));
        }
    }
}

fn main() -> std::process::ExitCode {
    match supervise() {
        Ok(status) => (status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)) as u8)
            .into(),
        Err(error) => {
            eprintln!("leanwake-supervisor: {error}");
            255.into()
        }
    }
}
