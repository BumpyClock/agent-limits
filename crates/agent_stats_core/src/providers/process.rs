use std::io;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) const OUTPUT_LIMIT: usize = 1_048_576;
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(super) struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: Option<ExitStatus>,
    pub stopped: bool,
}

pub(super) fn capture(
    command: Command,
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<CommandOutput, String> {
    let output = capture_until(command, input, Instant::now() + timeout, |_, _, _| false)?;
    if output.stopped {
        return Err("command timed out".into());
    }
    Ok(output)
}

pub(super) fn capture_until(
    mut command: Command,
    input: Option<&[u8]>,
    deadline: Instant,
    mut stop: impl FnMut(&[u8], &[u8], Instant) -> bool + Send,
) -> Result<CommandOutput, String> {
    // A dedicated scoped thread also permits synchronous providers called inside a Tokio runtime.
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("could not start command runtime: {error}"))?;
            runtime.block_on(async {
                if Instant::now() >= deadline {
                    return Err("command timed out before launch".into());
                }
                command
                    .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut command = tokio::process::Command::from(command);
                let mut child = command.kill_on_drop(true).spawn()
                    .map_err(|error| format!("could not launch command: {error}"))?;
                let result = async {
                    let mut stdout = child.stdout.take().ok_or("command stdout unavailable")?;
                    let mut stderr = child.stderr.take().ok_or("command stderr unavailable")?;
                    let input = async {
                        if let Some(input) = input {
                            let mut stdin = child.stdin.take().ok_or("command stdin unavailable")?;
                            stdin.write_all(input).await
                                .map_err(|error| format!("could not write command input: {error}"))?;
                            stdin.shutdown().await
                                .map_err(|error| format!("could not close command input: {error}"))?;
                        }
                        Ok::<(), String>(())
                    };
                    tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), input)
                        .await.map_err(|_| "command input timed out")??;
                    let mut output = CommandOutput {
                        stdout: Vec::new(), stderr: Vec::new(), status: None, stopped: false,
                    };
                    let mut stdout_closed = false;
                    let mut stderr_closed = false;
                    let mut last_output = Instant::now();
                    let mut stdout_buffer = [0u8; 8192];
                    let mut stderr_buffer = [0u8; 8192];
                    loop {
                        if output.status.is_none() {
                            output.status = child.try_wait()
                                .map_err(|error| format!("could not wait for command: {error}"))?;
                        }
                        if stdout_closed && stderr_closed && output.status.is_some() {
                            return Ok(output);
                        }
                        if Instant::now() >= deadline || stop(&output.stdout, &output.stderr, last_output) {
                            output.stopped = true;
                            return Ok(output);
                        }
                        tokio::select! {
                            count = stdout.read(&mut stdout_buffer), if !stdout_closed => {
                                let count = count.map_err(|error| format!("could not read command stdout: {error}"))?;
                                stdout_closed = count == 0;
                                if count > 0 {
                                    if output.stdout.len() + output.stderr.len() + count > OUTPUT_LIMIT {
                                        return Err("command output exceeded 1 MiB limit".into());
                                    }
                                    output.stdout.extend_from_slice(&stdout_buffer[..count]);
                                    last_output = Instant::now();
                                }
                            }
                            count = stderr.read(&mut stderr_buffer), if !stderr_closed => {
                                let count = count.map_err(|error| format!("could not read command stderr: {error}"))?;
                                stderr_closed = count == 0;
                                if count > 0 {
                                    if output.stdout.len() + output.stderr.len() + count > OUTPUT_LIMIT {
                                        return Err("command output exceeded 1 MiB limit".into());
                                    }
                                    output.stderr.extend_from_slice(&stderr_buffer[..count]);
                                    last_output = Instant::now();
                                }
                            }
                            () = tokio::time::sleep(Duration::from_millis(10)) => {}
                        }
                    }
                }.await;
                // Unix readiness IO is canceled by dropping these readers. Windows Tokio stdio instead
                // uses blocking-pool reads, so runtime shutdown can still wait for inherited handles.
                let cleanup = async {
                    if !matches!(child.try_wait(), Ok(Some(_)))
                        && let Err(error) = child.start_kill()
                    {
                        log::debug!("could not signal owned command child: {error}");
                    }
                    child.wait().await.map_err(|error| error.to_string())?;
                    Ok::<(), String>(())
                };
                match tokio::time::timeout(CLEANUP_TIMEOUT, cleanup).await {
                    Ok(Ok(())) => result,
                    Ok(Err(error)) => Err(format!("command cleanup failed: {error}")),
                    Err(_) => Err("command cleanup timed out after 1 second".into()),
                }
            })
        }).join().map_err(|_| "command worker panicked".to_string())?
    })
}

pub(super) fn prepare_pty_reader(master: &dyn portable_pty::MasterPty) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::fd::{AsRawFd, RawFd};
        struct Descriptor(RawFd);
        impl AsRawFd for Descriptor {
            fn as_raw_fd(&self) -> RawFd {
                self.0
            }
        }
        let descriptor = master
            .as_raw_fd()
            .ok_or("terminal descriptor unavailable")?;
        filedescriptor::FileDescriptor::dup(&Descriptor(descriptor))
            .and_then(|mut descriptor| descriptor.set_non_blocking(true))
            .map_err(|error| format!("could not make terminal IO nonblocking: {error}"))?;
    }
    // Portable-pty exposes no cancellable Windows reader. Its blocking join remains a documented gap.
    #[cfg(not(unix))]
    let _ = master;
    Ok(())
}

pub(super) fn read_pty(
    reader: &mut dyn io::Read,
    stopped: &AtomicBool,
    mut chunk: impl FnMut(&[u8]) -> io::Result<bool>,
) -> io::Result<()> {
    let mut buffer = [0u8; 4096];
    let mut total = 0;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                total += count;
                if total > OUTPUT_LIMIT {
                    return Err(io::Error::other("terminal output exceeded 1 MiB limit"));
                }
                if !chunk(&buffer[..count])? {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if stopped.load(Ordering::Relaxed) {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if stopped.load(Ordering::Relaxed) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn finish_pty_reader(
    stopped: &AtomicBool,
    reader: JoinHandle<io::Result<()>>,
) -> Result<(), String> {
    stopped.store(true, Ordering::Relaxed);
    reader
        .join()
        .map_err(|_| "terminal reader panicked".to_string())?
        .map_err(|error| format!("terminal reader failed: {error}"))
}

pub(super) struct OwnedPtyChild {
    child: Box<dyn portable_pty::Child + Send>,
    reaped: bool,
}

impl OwnedPtyChild {
    pub fn new(child: Box<dyn portable_pty::Child + Send>) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    pub fn stop(&mut self) -> Result<(), String> {
        if self.reaped {
            return Ok(());
        }
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            self.reaped = true;
            return Ok(());
        }
        if let Err(error) = self.child.kill() {
            log::debug!("could not signal owned terminal child: {error}");
        }
        let deadline = Instant::now() + CLEANUP_TIMEOUT;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    self.reaped = true;
                    return Ok(());
                }
                Ok(None) => {}
                Err(error) => log::debug!("could not reap owned terminal child: {error}"),
            }
            if Instant::now() >= deadline {
                return Err("terminal child cleanup timed out".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl std::ops::Deref for OwnedPtyChild {
    type Target = dyn portable_pty::Child + Send;
    fn deref(&self) -> &Self::Target {
        &*self.child
    }
}

impl std::ops::DerefMut for OwnedPtyChild {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut *self.child
    }
}

impl Drop for OwnedPtyChild {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            log::error!("{error}");
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc};

    fn fixture(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", script])
            .env_clear()
            .env("PATH", "/usr/bin:/bin");
        command
    }

    struct Descendant(std::path::PathBuf);

    impl Drop for Descendant {
        fn drop(&mut self) {
            if let Ok(pid) = std::fs::read_to_string(&self.0) {
                match Command::new("/bin/kill")
                    .args(["-KILL", pid.trim()])
                    .status()
                {
                    Ok(status) if status.success() => {}
                    Ok(status) => eprintln!("fixture cleanup exited {status}"),
                    Err(error) => eprintln!("fixture cleanup failed: {error}"),
                }
            }
        }
    }

    fn assert_reaped(pid_file: &std::path::Path) {
        let pid = std::fs::read_to_string(pid_file).expect("owned fixture pid");
        let status = Command::new("/bin/kill")
            .args(["-0", pid.trim()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("pid probe");
        assert!(!status.success(), "owned direct child must be reaped");
    }

    #[test]
    fn captures_both_streams_and_exit_status_with_input() {
        let output = capture(
            fixture("read line; printf 'out:%s' \"$line\"; printf 'err' >&2; exit 7"),
            Some(b"/status\n"),
            Duration::from_secs(2),
        )
        .expect("fixture capture");
        assert_eq!(output.stdout, b"out:/status");
        assert_eq!(output.stderr, b"err");
        assert_eq!(output.status.and_then(|status| status.code()), Some(7));
        assert!(!output.stopped);
    }

    #[test]
    fn kills_and_reaps_child_on_timeout() {
        let directory = tempfile::tempdir().expect("directory");
        let pid_file = directory.path().join("child.pid");
        let mut command = fixture("printf '%s' $$ > \"$1\"; exec sleep 10");
        command.arg("fixture").arg(&pid_file);
        let started = Instant::now();
        let error = capture(command, None, Duration::from_millis(150)).expect_err("timeout");
        assert!(error.contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_reaped(&pid_file);
    }

    #[test]
    fn inherited_stdout_and_stderr_cannot_outlive_command_deadline() {
        let directory = tempfile::tempdir().expect("directory");
        let descendant_file = directory.path().join("descendant.pid");
        let _descendant = Descendant(descendant_file.clone());
        let mut command =
            fixture("trap '' HUP; sleep 10 & printf '%s' $! > \"$1\"; printf 'finished'; exit 0");
        command.arg("fixture").arg(&descendant_file);
        let started = Instant::now();
        let error = capture(command, None, Duration::from_millis(150))
            .expect_err("descendant retains both descriptors");
        assert!(error.contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(descendant_file.exists());
    }

    #[test]
    fn output_limit_kills_and_reaps_noisy_child_on_either_stream() {
        for redirect in ["", ">&2"] {
            let directory = tempfile::tempdir().expect("directory");
            let pid_file = directory.path().join("child.pid");
            let mut command = fixture(&format!(
                "printf '%s' $$ > \"$1\"; exec yes fixture {redirect}"
            ));
            command.arg("fixture").arg(&pid_file);
            let started = Instant::now();
            let error = capture(command, None, Duration::from_secs(2)).expect_err("bounded output");
            assert!(error.contains("1 MiB"), "{error}");
            assert!(started.elapsed() < Duration::from_secs(3));
            assert_reaped(&pid_file);
        }
    }

    #[test]
    fn input_failure_still_kills_and_reaps_owned_child() {
        let directory = tempfile::tempdir().expect("directory");
        let pid_file = directory.path().join("child.pid");
        let mut command = fixture("printf '%s' $$ > \"$1\"; exec 0<&-; exec sleep 10");
        command.arg("fixture").arg(&pid_file);
        let error = capture(
            command,
            Some(&vec![b'x'; 1_048_576]),
            Duration::from_secs(2),
        )
        .expect_err("closed input");
        assert!(error.contains("input"), "{error}");
        assert_reaped(&pid_file);
    }

    #[test]
    fn expired_deadline_does_not_spawn() {
        let directory = tempfile::tempdir().expect("directory");
        let marker = directory.path().join("spawned");
        let mut command = fixture("touch \"$1\"");
        command.arg("fixture").arg(&marker);
        assert!(capture_until(command, None, Instant::now(), |_, _, _| false).is_err());
        assert!(!marker.exists());
    }

    #[test]
    fn early_stop_preserves_partial_output_and_reaps_child() {
        let directory = tempfile::tempdir().expect("directory");
        let pid_file = directory.path().join("child.pid");
        let mut command = fixture("printf '%s' $$ > \"$1\"; printf 'known usage'; exec sleep 10");
        command.arg("fixture").arg(&pid_file);
        let output = capture_until(
            command,
            None,
            Instant::now() + Duration::from_secs(2),
            |stdout, _, _| !stdout.is_empty(),
        )
        .expect("early stop");
        assert_eq!(output.stdout, b"known usage");
        assert!(output.stopped);
        assert_reaped(&pid_file);
    }

    #[test]
    fn pty_reader_cleans_up_after_direct_exit() {
        let directory = tempfile::tempdir().expect("directory");
        let descendant_file = directory.path().join("descendant.pid");
        let _descendant = Descendant(descendant_file.clone());
        let pair = portable_pty::native_pty_system()
            .openpty(Default::default())
            .expect("PTY");
        prepare_pty_reader(&*pair.master).expect("nonblocking PTY");
        let mut reader = pair.master.try_clone_reader().expect("reader");
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.args([
            "-c",
            "trap '' HUP; sleep 10 & printf '%s' $! > \"$1\"; printf 'fixture-ready'; exit 0",
            "fixture",
        ]);
        command.arg(&descendant_file);
        command.env_clear();
        command.env("PATH", "/usr/bin:/bin");
        let child = pair.slave.spawn_command(command).expect("fixture child");
        let mut child = OwnedPtyChild::new(child);
        drop(pair.slave);
        let stopped = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let task = std::thread::spawn({
            let stopped = stopped.clone();
            move || {
                read_pty(&mut reader, &stopped, |chunk| {
                    Ok(sender.send(chunk.to_vec()).is_ok())
                })
            }
        });
        let output = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("fixture output");
        assert!(String::from_utf8_lossy(&output).contains("fixture-ready"));
        let deadline = Instant::now() + Duration::from_secs(2);
        while child.try_wait().expect("wait").is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(20));
        let started = Instant::now();
        child.stop().expect("reap");
        drop(pair.master);
        finish_pty_reader(&stopped, task).expect("reader cancellation");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn nonblocking_reader_cancels_with_a_live_descendant_holding_its_descriptor() {
        let directory = tempfile::tempdir().expect("directory");
        let descendant_file = directory.path().join("descendant.pid");
        let _descendant = Descendant(descendant_file.clone());
        let mut command =
            fixture("sleep 10 & printf '%s' $! > \"$1\"; printf 'fixture-ready'; exit 0");
        command
            .arg("fixture")
            .arg(&descendant_file)
            .stdout(Stdio::piped());
        let mut child = command.spawn().expect("fixture child");
        let stdout = child.stdout.take().expect("stdout");
        let mut reader = filedescriptor::FileDescriptor::dup(&stdout).expect("duplicate stdout");
        reader.set_non_blocking(true).expect("nonblocking pipe");
        drop(stdout);
        let stopped = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let task = std::thread::spawn({
            let stopped = stopped.clone();
            move || {
                read_pty(&mut reader, &stopped, |chunk| {
                    Ok(sender.send(chunk.to_vec()).is_ok())
                })
            }
        });
        receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("fixture output");
        child.wait().expect("direct child exit");
        std::thread::sleep(Duration::from_millis(20));
        assert!(
            !task.is_finished(),
            "fixture must retain the descriptor after direct-child exit"
        );
        let started = Instant::now();
        finish_pty_reader(&stopped, task).expect("reader cancellation");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn reader_capture_failure_propagates_instead_of_returning_partial_success() {
        let error = read_pty(&mut io::repeat(b'x'), &AtomicBool::new(false), |_| {
            Err(io::Error::other("fixture capture failed"))
        })
        .expect_err("capture failure");
        assert!(error.to_string().contains("fixture capture failed"));
    }

    #[test]
    fn cancellation_also_stops_repeatedly_interrupted_reads() {
        struct Interrupted;
        impl io::Read for Interrupted {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::Interrupted.into())
            }
        }
        read_pty(&mut Interrupted, &AtomicBool::new(true), |_| Ok(true)).expect("canceled reader");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn synchronous_provider_capture_can_be_called_inside_a_runtime() {
        let output = capture(
            fixture("printf runtime-fixture"),
            None,
            Duration::from_secs(2),
        )
        .expect("nested caller runtime");
        assert_eq!(output.stdout, b"runtime-fixture");
    }

    #[test]
    fn pty_output_overflow_is_an_error_not_partial_success() {
        let mut reader = io::repeat(b'x');
        let mut captured = 0;
        let result = read_pty(&mut reader, &AtomicBool::new(false), |chunk| {
            captured += chunk.len();
            Ok(true)
        });
        assert!(result.expect_err("overflow").to_string().contains("1 MiB"));
        assert_eq!(captured, OUTPUT_LIMIT);
    }
}
