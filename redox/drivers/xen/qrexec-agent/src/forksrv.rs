//! Fork server: every service the agent runs is forked by a helper process that the
//! agent forks first thing in main(), before any thread exists.
//!
//! Why: on Redox, fork() in a multi-threaded process copies the memory of locks other threads
//! hold at that moment (redox-rt's locks are spin locks). The child then spins on such a lock
//! for good, before it reaches exec: fork-during-thread stalls. The relibc fix (8600b30a)
//! clears the locks it knows of in the child; the bench still showed a pre-exec child at
//! 100 % CPU (observed 2026-12-12). The helper has one thread and never makes one, so
//! nothing it forks can inherit a held lock, whatever lock it is.
//!
//! Protocol on a socketpair: the agent sends {u32 len LE, JSON spec} in one sendmsg with four
//! descriptors (SCM_RIGHTS, moved out of the agent): the service's stdin, stdout and stderr and
//! the write end of a status pipe. The helper forks a watcher W (one thread too), which forks
//! the service S (descriptors 0-2 set, every other one closed, uid/gid, home, execve), writes
//! S's pid (u32 LE, 0 = fork failed) to the status pipe, waits for S and writes its exit code
//! (u32 LE; 0x8000_0000 | signal when killed). The helper reaps finished watchers.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::io::{FromRawFd, RawFd};
use std::sync::Mutex;
use std::time::Duration;

/// What to run: built by the agent, run by the helper.
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub cwd: Option<String>,
}

const KILLED: u32 = 0x8000_0000;
const MAX_SPEC: usize = 1 << 20;

static SERVER: Mutex<Option<RawFd>> = Mutex::new(None);

/// Fork the helper. Call first thing in main(), before anything can start a thread.
pub fn start() -> Result<(), String> {
    let mut sv = [0 as libc::c_int; 2];
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sv.as_mut_ptr()) } != 0 {
        return Err(format!("socketpair: {}", io::Error::last_os_error()));
    }
    match unsafe { libc::fork() } {
        -1 => Err(format!("fork: {}", io::Error::last_os_error())),
        0 => {
            unsafe { libc::close(sv[0]) };
            serve(sv[1]);
            unsafe { libc::_exit(0) }
        }
        _ => {
            unsafe { libc::close(sv[1]) };
            *SERVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(sv[0]);
            Ok(())
        }
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn encode(s: &Spec) -> Vec<u8> {
    // u32 fields and length-prefixed strings; no serde needed in the helper.
    let mut b = Vec::new();
    put_str(&mut b, &s.program);
    b.extend_from_slice(&(s.args.len() as u32).to_le_bytes());
    for a in &s.args {
        put_str(&mut b, a);
    }
    b.extend_from_slice(&(s.env.len() as u32).to_le_bytes());
    for (k, v) in &s.env {
        put_str(&mut b, &format!("{k}={v}"));
    }
    b.extend_from_slice(&s.uid.map(|u| u as i64).unwrap_or(-1).to_le_bytes());
    b.extend_from_slice(&s.gid.map(|g| g as i64).unwrap_or(-1).to_le_bytes());
    put_str(&mut b, s.cwd.as_deref().unwrap_or(""));
    b
}

struct Rd<'a>(&'a [u8]);
impl Rd<'_> {
    fn n<const N: usize>(&mut self) -> Option<[u8; N]> {
        if self.0.len() < N {
            return None;
        }
        let (a, r) = self.0.split_at(N);
        self.0 = r;
        a.try_into().ok()
    }
    fn u32(&mut self) -> Option<u32> {
        self.n::<4>().map(u32::from_le_bytes)
    }
    fn i64(&mut self) -> Option<i64> {
        self.n::<8>().map(i64::from_le_bytes)
    }
    fn cstr(&mut self) -> Option<CString> {
        let l = self.u32()? as usize;
        if self.0.len() < l {
            return None;
        }
        let (a, r) = self.0.split_at(l);
        self.0 = r;
        CString::new(a).ok()
    }
}

struct Decoded {
    program: CString,
    argv: Vec<CString>,
    envp: Vec<CString>,
    uid: i64,
    gid: i64,
    cwd: CString,
}

fn decode(b: &[u8]) -> Option<Decoded> {
    let mut r = Rd(b);
    let program = r.cstr()?;
    let mut argv = vec![program.clone()];
    for _ in 0..r.u32()? {
        argv.push(r.cstr()?);
    }
    let mut envp = Vec::new();
    for _ in 0..r.u32()? {
        envp.push(r.cstr()?);
    }
    Some(Decoded { program, argv, envp, uid: r.i64()?, gid: r.i64()?, cwd: r.cstr()? })
}

/// A service started through the helper.
pub struct Child {
    pub pid: i32,
    status: File,
    buf: Vec<u8>,
    code: Option<u32>,
}

impl Child {
    /// The exit code once the service has exited (None while it runs).
    pub fn try_wait(&mut self) -> Option<u32> {
        if self.code.is_none() {
            let mut b = [0u8; 4];
            loop {
                match self.status.read(&mut b[..4 - self.buf.len()]) {
                    Ok(0) => {
                        // The watcher went away without a code.
                        self.code = Some(u32::MAX);
                        break;
                    }
                    Ok(n) => {
                        self.buf.extend_from_slice(&b[..n]);
                        if self.buf.len() == 4 {
                            self.code = Some(u32::from_le_bytes(self.buf[..4].try_into().unwrap()));
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break, // WouldBlock: still running
                }
            }
        }
        self.code
    }
    pub fn wait(&mut self) -> u32 {
        loop {
            if let Some(c) = self.try_wait() {
                return c;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    pub fn kill(&self) {
        if self.pid > 0 && self.code.is_none() {
            unsafe { libc::kill(self.pid, libc::SIGKILL) };
        }
    }
    /// Code as the agent reports it: the exit status, or `problem` when killed or lost.
    pub fn exit_code(c: u32, problem: u32) -> u32 {
        if c & KILLED != 0 { problem } else { c }
    }
}

/// Run `spec` with the given descriptors as its stdin, stdout and stderr. The three
/// descriptors are handed to the helper and are no longer the agent's afterwards.
pub fn spawn(spec: &Spec, fds: [RawFd; 3]) -> Result<Child, String> {
    let mut p = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(p.as_mut_ptr()) } != 0 {
        let e = io::Error::last_os_error();
        for fd in fds {
            unsafe { libc::close(fd) };
        }
        return Err(format!("status pipe: {e}"));
    }
    let mut status = unsafe { File::from_raw_fd(p[0]) };
    let body = encode(spec);
    if body.len() > MAX_SPEC {
        for fd in [fds[0], fds[1], fds[2], p[1]] {
            unsafe { libc::close(fd) };
        }
        return Err("command too long".into());
    }
    let mut msg = (body.len() as u32).to_le_bytes().to_vec();
    msg.extend_from_slice(&body);
    let send_fds: [libc::c_int; 4] = [fds[0], fds[1], fds[2], p[1]];
    {
        let g = SERVER.lock().unwrap_or_else(|e| e.into_inner());
        let sock = match *g {
            Some(s) => s,
            None => {
                for fd in send_fds {
                    unsafe { libc::close(fd) };
                }
                return Err("no fork server".into());
            }
        };
        send_with_fds(sock, &msg, &send_fds).map_err(|e| {
            // On failure the descriptors were not moved: close them here.
            for fd in send_fds {
                unsafe { libc::close(fd) };
            }
            format!("to the fork server: {e}")
        })?;
    }
    // The four descriptors now belong to the helper (Redox moves sent descriptors).
    let mut pid = [0u8; 4];
    status
        .read_exact(&mut pid)
        .map_err(|e| format!("fork server gave no pid: {e}"))?;
    let pid = u32::from_le_bytes(pid) as i32;
    if pid <= 0 {
        return Err("fork server could not fork".into());
    }
    unsafe {
        let fl = libc::fcntl(p[0], libc::F_GETFL);
        libc::fcntl(p[0], libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    Ok(Child { pid, status, buf: Vec::new(), code: None })
}

fn send_with_fds(sock: RawFd, data: &[u8], fds: &[libc::c_int]) -> io::Result<()> {
    let fdlen = std::mem::size_of_val(fds) as libc::c_uint;
    let space = unsafe { libc::CMSG_SPACE(fdlen) } as usize;
    let mut cbuf = vec![0u64; space.div_ceil(8)];
    let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut _, iov_len: data.len() };
    let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
    m.msg_iov = &mut iov;
    m.msg_iovlen = 1;
    m.msg_control = cbuf.as_mut_ptr().cast();
    m.msg_controllen = space as _;
    unsafe {
        let c = libc::CMSG_FIRSTHDR(&m);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(fdlen) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(c).cast::<libc::c_int>(), fds.len());
    }
    let mut sent = loop {
        let n = unsafe { libc::sendmsg(sock, &m, 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        break n as usize;
    };
    // The rest without descriptors (a stream may take a message in parts).
    while sent < data.len() {
        let n = unsafe { libc::write(sock, data[sent..].as_ptr().cast(), data.len() - sent) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        sent += n as usize;
    }
    Ok(())
}

/// Read one request: the bytes received so far and the descriptors that came with them.
fn recv_request(sock: RawFd) -> Option<(Vec<u8>, Vec<RawFd>)> {
    let mut buf = vec![0u8; 65536];
    let mut cbuf = vec![0u64; 64];
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
    m.msg_iov = &mut iov;
    m.msg_iovlen = 1;
    m.msg_control = cbuf.as_mut_ptr().cast();
    m.msg_controllen = (cbuf.len() * 8) as _;
    let n = loop {
        let n = unsafe { libc::recvmsg(sock, &mut m, 0) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break n;
    };
    if n <= 0 {
        return None; // the agent is gone
    }
    let mut fds = Vec::new();
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&m);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let k = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<libc::c_int>();
                let p = libc::CMSG_DATA(c).cast::<libc::c_int>();
                for i in 0..k {
                    fds.push(*p.add(i));
                }
            }
            c = libc::CMSG_NXTHDR(&m, c);
        }
    }
    buf.truncate(n as usize);
    // The rest of the message, if it came in parts.
    if buf.len() >= 4 {
        let want = 4 + u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
        if want <= 4 + MAX_SPEC {
            let mut f = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(sock) });
            while buf.len() < want {
                let mut t = vec![0u8; want - buf.len()];
                match f.read(&mut t) {
                    Ok(0) => return None,
                    Ok(k) => buf.extend_from_slice(&t[..k]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => return None,
                }
            }
        }
    }
    Some((buf, fds))
}

fn write_u32(fd: RawFd, v: u32) {
    let b = v.to_le_bytes();
    let mut off = 0;
    while off < 4 {
        let n = unsafe { libc::write(fd, b[off..].as_ptr().cast(), 4 - off) };
        if n <= 0 {
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        off += n as usize;
    }
}

/// The helper: one thread, forever (until the agent closes its end).
fn serve(sock: RawFd) {
    loop {
        // Reap finished watchers.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
        let Some((buf, fds)) = recv_request(sock) else { return };
        let req = if fds.len() == 4 && buf.len() >= 4 {
            let want = 4 + u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
            if buf.len() == want { decode(&buf[4..]) } else { None }
        } else {
            None
        };
        match req {
            None => {
                eprintln!("qrexec-agent fork server: bad request ({} bytes, {} descriptors)", buf.len(), fds.len());
                if fds.len() == 4 {
                    write_u32(fds[3], 0);
                }
            }
            Some(d) => run(&d, [fds[0], fds[1], fds[2], fds[3]]),
        }
        for fd in fds {
            unsafe { libc::close(fd) };
        }
    }
}

/// Fork the watcher; in it fork and exec the service, report its pid and its exit code.
fn run(d: &Decoded, fds: [RawFd; 4]) {
    let mut argv: Vec<*const libc::c_char> = d.argv.iter().map(|a| a.as_ptr()).collect();
    argv.push(std::ptr::null());
    let mut envp: Vec<*const libc::c_char> = d.envp.iter().map(|a| a.as_ptr()).collect();
    envp.push(std::ptr::null());
    match unsafe { libc::fork() } {
        -1 => write_u32(fds[3], 0),
        0 => unsafe {
            // Watcher W.
            let s = libc::fork();
            if s == 0 {
                // Service S.
                for (i, &fd) in fds[..3].iter().enumerate() {
                    if fd != i as RawFd {
                        libc::dup2(fd, i as RawFd);
                    }
                }
                for fd in 3..1024 {
                    libc::close(fd);
                }
                if !d.cwd.as_bytes().is_empty() {
                    libc::chdir(d.cwd.as_ptr());
                }
                if d.gid >= 0 && libc::setgid(d.gid as libc::gid_t) != 0 {
                    libc::_exit(126);
                }
                if d.uid >= 0 && libc::setuid(d.uid as libc::uid_t) != 0 {
                    libc::_exit(126);
                }
                libc::execve(d.program.as_ptr(), argv.as_ptr(), envp.as_ptr());
                libc::_exit(127);
            }
            for &fd in &fds[..3] {
                libc::close(fd);
            }
            if s < 0 {
                write_u32(fds[3], 0);
                libc::_exit(1);
            }
            write_u32(fds[3], s as u32);
            let mut st: libc::c_int = 0;
            loop {
                let r = libc::waitpid(s, &mut st, 0);
                if r == s {
                    break;
                }
                if r < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    st = -1;
                    break;
                }
            }
            let code = if st == -1 {
                KILLED
            } else if libc::WIFEXITED(st) {
                libc::WEXITSTATUS(st) as u32
            } else {
                KILLED | (libc::WTERMSIG(st) as u32 & 0xff)
            };
            write_u32(fds[3], code);
            libc::_exit(0);
        },
        _ => {}
    }
}
