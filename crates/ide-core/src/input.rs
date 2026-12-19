//! Bounded, ordered process input. Only the worker touches the OS writer.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
#[cfg(any(not(unix), test))]
use std::time::Duration;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_WRITES: usize = 1024;
#[cfg(any(not(unix), test))]
const RETRY: Duration = Duration::from_millis(4);

#[derive(Default)]
struct State {
    queue: VecDeque<Vec<u8>>,
    bytes: usize,
    finished: bool,
    aborted: bool,
    error: Option<String>,
}

/// One worker per pipe/PTY. The byte budget includes the in-flight write.
/// Rejected writes enqueue nothing. Dropping this handle discards pending input
/// without joining the worker; `finish` instead drains accepted input before EOF.
pub struct InputWriter {
    shared: Arc<(Mutex<State>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl InputWriter {
    /// On Unix, pass the readiness hook returned by `nonblocking` for this writer.
    pub fn new(
        name: String,
        mut writer: Box<dyn Write + Send>,
        #[cfg(unix)] mut wait_writable: impl FnMut() -> io::Result<()> + Send + 'static,
        on_error: impl FnOnce(io::Error) + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let worker_shared = shared.clone();
        let worker = std::thread::Builder::new().name(name).spawn(move || {
            let (lock, wake) = &*worker_shared;
            let result = (|| {
                loop {
                    let data = {
                        let mut state = lock.lock().unwrap();
                        while state.queue.is_empty() && !state.finished && !state.aborted {
                            state = wake.wait(state).unwrap();
                        }
                        if state.aborted {
                            return Ok(());
                        }
                        let Some(data) = state.queue.pop_front() else { return Ok(()) };
                        data
                    };
                    let mut offset = 0;
                    loop {
                        if lock.lock().unwrap().aborted {
                            return Ok(());
                        }
                        let flushing = offset == data.len();
                        let result = if !flushing {
                            writer.write(&data[offset..]).and_then(|n| {
                                if n == 0 {
                                    Err(io::ErrorKind::WriteZero.into())
                                } else {
                                    offset += n;
                                    Ok(())
                                }
                            })
                        } else {
                            writer.flush()
                        };
                        match result {
                            Ok(()) if flushing => break,
                            Ok(()) => {}
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                #[cfg(unix)]
                                match wait_writable() {
                                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                                    result => result?,
                                }
                                #[cfg(not(unix))]
                                {
                                    let state = lock.lock().unwrap();
                                    if state.aborted {
                                        return Ok(());
                                    }
                                    drop(wake.wait_timeout(state, RETRY).unwrap());
                                }
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    let len = data.len();
                    drop(data);
                    let mut state = lock.lock().unwrap();
                    state.bytes = state.bytes.saturating_sub(len);
                }
            })();
            if let Err(e) = result {
                let mut state = lock.lock().unwrap();
                if state.aborted {
                    return;
                }
                state.error = Some(e.to_string());
                state.queue.clear();
                state.bytes = 0;
                drop(state);
                on_error(e);
            }
        })?;
        Ok(Self { shared, worker: Some(worker) })
    }

    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        let (lock, wake) = &*self.shared;
        let mut state = lock.lock().unwrap();
        if let Some(error) = &state.error {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, error.clone()));
        }
        if state.finished || state.aborted {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdin is closed"));
        }
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > MAX_BYTES.saturating_sub(state.bytes) || state.queue.len() >= MAX_WRITES {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Input queue is full (4 MiB or 1024 writes); input was not sent.",
            ));
        }
        state.bytes += data.len();
        state.queue.push_back(data.to_vec());
        wake.notify_one();
        Ok(())
    }

    /// Send EOF after the accepted writes, without waiting for the child to read.
    pub fn finish(&self) {
        let (lock, wake) = &*self.shared;
        lock.lock().unwrap().finished = true;
        wake.notify_one();
    }

    pub fn close(&self) {
        let (lock, wake) = &*self.shared;
        let mut state = lock.lock().unwrap();
        state.aborted = true;
        state.queue.clear();
        wake.notify_one();
    }
}

impl Drop for InputWriter {
    fn drop(&mut self) {
        self.close();
        let Some(worker) = self.worker.take() else { return };
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            // A cancellation can race with entry into WriteFile, so retry off
            // the caller's thread until the worker observes the closed queue.
            let _ = std::thread::Builder::new().name("openidea-input-cancel".into()).spawn(move || {
                while !worker.is_finished() {
                    unsafe {
                        windows_sys::Win32::System::IO::CancelSynchronousIo(worker.as_raw_handle());
                    }
                    std::thread::sleep(RETRY);
                }
                let _ = worker.join();
            });
        }
        #[cfg(not(windows))]
        drop(worker);
    }
}

/// Make a writer nonblocking and return its readiness hook. PTY clones share file
/// status flags, so readers must also handle WouldBlock.
#[cfg(unix)]
pub fn nonblocking(fd: std::os::fd::RawFd) -> io::Result<impl FnMut() -> io::Result<()> + Send> {
    let wait = readiness(fd, libc::POLLOUT)?;
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(wait)
}

/// Wait for output from a nonblocking PTY without delaying the child's next read.
#[cfg(unix)]
pub fn readable(fd: std::os::fd::RawFd) -> io::Result<impl FnMut() -> io::Result<()> + Send> {
    readiness(fd, libc::POLLIN)
}

#[cfg(unix)]
fn readiness(fd: std::os::fd::RawFd, events: libc::c_short) -> io::Result<impl FnMut() -> io::Result<()> + Send> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // Own a duplicate so the hook remains valid if the caller closes its fd.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl returned a new, owned descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(duplicate) };
    Ok(move || {
        let mut pollfd = libc::pollfd { fd: fd.as_raw_fd(), events, revents: 0 };
        // Readiness wakes immediately; the timeout only bounds abort latency.
        if unsafe { libc::poll(&mut pollfd, 1, 50) } == -1 {
            return Err(io::Error::last_os_error());
        }
        if pollfd.revents & libc::POLLNVAL != 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        Ok(())
    })
}

