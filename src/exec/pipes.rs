//! Nonblocking, bounded collection of a child's stdout and stderr.
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::process::Child;
use std::time::{Duration, Instant};

use super::process::STDERR_CAP;

trait Pipe: Read + AsRawFd {}
impl<T: Read + AsRawFd> Pipe for T {}

pub(super) struct Pipes {
    streams: [Option<Box<dyn Pipe>>; 2],
    tails: [Vec<u8>; 2],
}

impl Pipes {
    pub(super) fn new(child: &mut Child) -> io::Result<Self> {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "stdout is not piped"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "stderr is not piped"))?;
        let streams: [Option<Box<dyn Pipe>>; 2] = [Some(Box::new(stdout)), Some(Box::new(stderr))];
        for stream in streams.iter().flatten() {
            let fd = stream.as_raw_fd();
            let flags = retry_interrupted(|| unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
            retry_interrupted(|| unsafe {
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK)
            })?;
        }
        Ok(Self {
            streams,
            tails: [Vec::new(), Vec::new()],
        })
    }

    pub(super) fn is_open(&self) -> bool {
        self.streams.iter().any(Option::is_some)
    }

    /// Poll for at most ten milliseconds, reading at most 16 KiB per stream.
    pub(super) fn poll(
        &mut self,
        deadline: Instant,
        mut push: impl FnMut(usize, &[u8]),
    ) -> io::Result<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !self.is_open() {
            return Ok(());
        }
        let mut fds = self.streams.each_ref().map(|p| libc::pollfd {
            fd: p.as_ref().map_or(-1, |p| p.as_raw_fd()),
            events: libc::POLLIN,
            revents: 0,
        });
        let ms = remaining.min(Duration::from_millis(10)).as_millis().max(1) as libc::c_int;
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::Interrupted {
                Ok(())
            } else {
                Err(err)
            };
        }
        for (i, fd) in fds.iter().enumerate() {
            if fd.revents & libc::POLLNVAL != 0 {
                return Err(io::Error::from_raw_os_error(libc::EBADF));
            }
            if fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                self.read_limit(i, 16384, Some(deadline), &mut push)?;
            }
        }
        Ok(())
    }

    /// Snapshot both pipe buffers before reading either; never wait for writers.
    pub(super) fn drain_pending(&mut self, mut push: impl FnMut(usize, &[u8])) -> io::Result<()> {
        let mut pending = [0usize; 2];
        for (i, stream) in self.streams.iter().enumerate() {
            if let Some(stream) = stream {
                let mut count: libc::c_int = 0;
                retry_interrupted(|| unsafe {
                    libc::ioctl(stream.as_raw_fd(), libc::FIONREAD, &mut count)
                })?;
                pending[i] = count.max(0) as usize;
            }
        }
        for (i, count) in pending.into_iter().enumerate() {
            self.read_limit(i, count, None, &mut push)?;
        }
        Ok(())
    }

    fn read_limit(
        &mut self,
        i: usize,
        limit: usize,
        deadline: Option<Instant>,
        push: &mut impl FnMut(usize, &[u8]),
    ) -> io::Result<()> {
        let mut consumed = 0;
        let mut interruptions = 0;
        while consumed < limit && deadline.is_none_or(|d| Instant::now() < d) {
            let mut buf = [0u8; 4096];
            let Some(stream) = self.streams[i].as_mut() else {
                break;
            };
            let size = (limit - consumed).min(buf.len());
            match stream.read(&mut buf[..size]) {
                Ok(0) => {
                    self.streams[i] = None;
                    break;
                }
                Ok(n) => {
                    consumed += n;
                    interruptions = 0;
                    push(i, &buf[..n]);
                    let tail = &mut self.tails[i];
                    tail.extend_from_slice(&buf[..n]);
                    if tail.len() > STDERR_CAP * 2 {
                        tail.drain(..tail.len() - STDERR_CAP);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted && deadline.is_some() => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted && interruptions < 63 => {
                    interruptions += 1;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub(super) fn into_tails(mut self) -> [Vec<u8>; 2] {
        for tail in &mut self.tails {
            if tail.len() > STDERR_CAP {
                tail.drain(..tail.len() - STDERR_CAP);
            }
        }
        self.tails
    }
}

// Bound retries so a sustained signal storm cannot trap the caller forever.
fn retry_interrupted(mut call: impl FnMut() -> libc::c_int) -> io::Result<libc::c_int> {
    let mut interruptions = 0;
    loop {
        let rc = call();
        if rc >= 0 {
            return Ok(rc);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted || interruptions == 63 {
            return Err(err);
        }
        interruptions += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn drains_both_snapshots_without_waiting_for_inherited_writers() {
        let mut child = Command::new("sh")
            .args(["-c", "printf out; printf err >&2; sleep 1 &"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipes = Pipes::new(&mut child).unwrap();
        child.wait().unwrap();
        let start = Instant::now();
        let mut seen = [Vec::new(), Vec::new()];
        pipes
            .drain_pending(|i, b| seen[i].extend_from_slice(b))
            .unwrap();
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(seen, [b"out".to_vec(), b"err".to_vec()]);
        assert_eq!(pipes.into_tails(), seen);
    }

    #[test]
    fn polling_handles_hup_and_keeps_tail_bounded() {
        let mut child = Command::new("sh")
            .args(["-c", "head -c 150000 /dev/zero; printf end >&2"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipes = Pipes::new(&mut child).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut counts = [0; 2];
        while pipes.is_open() && Instant::now() < deadline {
            pipes.poll(deadline, |i, b| counts[i] += b.len()).unwrap();
        }
        assert!(!pipes.is_open());
        assert!(child.wait().unwrap().success());
        assert_eq!(counts, [150000, 3]);
        let tails = pipes.into_tails();
        assert_eq!(tails[0].len(), STDERR_CAP);
        assert_eq!(tails[1], b"end");
    }
}
