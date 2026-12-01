//! Starting programs. The app has no console on Windows, so each console
//! program it starts (git, hc, curl) would open a window of its own.

use std::ffi::OsStr;
use std::process::Command;

pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Shells can open /dev/tty even with stdin redirected. Keep captured
/// commands from stopping the app's process group when it is a background job.
pub fn detached_command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = command(program);
    #[cfg(unix)]
    detach(&mut cmd, has_controlling_terminal());
    cmd
}

/// A group of its own keeps the child out of the app's process group and lets
/// std start it with posix_spawn. A pre_exec hook forces fork(), which holds
/// every allocator lock while it copies the app; on a busy machine that stalls
/// the window and the control socket for as long as the fork takes. Only an app
/// started from a terminal has a /dev/tty to protect, and only that case needs
/// the new session (setsid is not stable for posix_spawn yet).
#[cfg(unix)]
fn detach(cmd: &mut Command, new_session: bool) {
    use std::os::unix::process::CommandExt;
    if !new_session {
        cmd.process_group(0);
        return;
    }
    // SAFETY: setsid is async-signal-safe and runs only in the new child.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(unix)]
fn has_controlling_terminal() -> bool {
    // SAFETY: open and close of a fixed path; O_NOCTTY never acquires a terminal.
    let fd = unsafe { libc::open(c"/dev/tty".as_ptr(), libc::O_RDONLY | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if fd < 0 {
        return false;
    }
    unsafe { libc::close(fd) };
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::process::Stdio;

    thread_local! {
        static FORKS: Cell<u32> = const { Cell::new(0) };
    }

    extern "C" fn count_fork() {
        FORKS.with(|f| f.set(f.get() + 1));
    }

    /// fork() runs pthread_atfork handlers in the forking thread; posix_spawn does not.
    fn forks_while(spawn: impl FnOnce()) -> u32 {
        static REGISTER: std::sync::Once = std::sync::Once::new();
        REGISTER.call_once(|| unsafe {
            libc::pthread_atfork(Some(count_fork), None, None);
        });
        FORKS.with(|f| f.set(0));
        spawn();
        FORKS.with(|f| f.get())
    }

    fn run(new_session: bool) -> (u32, i32, i32, i32) {
        let mut pgid = -1;
        let mut sid = -1;
        let mut pid = -1;
        let forks = forks_while(|| {
            let mut cmd = command("/bin/sleep");
            cmd.arg("5").stdin(Stdio::null());
            detach(&mut cmd, new_session);
            let mut child = cmd.spawn().unwrap();
            pid = child.id() as i32;
            pgid = unsafe { libc::getpgid(pid) };
            sid = unsafe { libc::getsid(pid) };
            let _ = child.kill();
            let _ = child.wait();
        });
        (forks, pid, pgid, sid)
    }

    #[test]
    fn without_a_terminal_the_child_is_spawned_without_forking_the_app() {
        let (forks, pid, pgid, _) = run(false);
        assert_eq!(forks, 0, "posix_spawn must not fork the app");
        assert_eq!(pgid, pid, "the child leads a process group of its own");
        assert_ne!(pgid, unsafe { libc::getpgrp() });
    }

    #[test]
    fn with_a_terminal_the_child_still_gets_a_session_of_its_own() {
        let (forks, pid, pgid, sid) = run(true);
        assert_eq!(forks, 1, "the counter sees the fork the pre_exec hook needs");
        assert_eq!((pgid, sid), (pid, pid), "the child leads its own session");
    }
}
