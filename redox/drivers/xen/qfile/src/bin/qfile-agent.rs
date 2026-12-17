//! qfile-agent: send files as the Qubes file copy stream on stdout, then read
//! the receiver's result from stdin (Redox version of Qubes's qfile-agent,
//! run by qvm-copy through qrexec-client-vm and qubes.Filecopy).
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use qfile::*;

struct Out {
    w: io::BufWriter<io::Stdout>,
    crc: Crc,
    bytes: u64,
    /// set when a write to the receiver failed: it has stopped reading,
    /// usually because it refused the copy and already sent its reason
    broken: bool,
}

impl Out {
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.crc.update(b);
        self.bytes += b.len() as u64;
        self.w.write_all(b).inspect_err(|_| self.broken = true)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush().inspect_err(|_| self.broken = true)
    }
}

/// The receiver's result: error code, CRC-32, and the last name it saw.
/// None if it sent nothing (it failed, or it never answered).
fn read_result() -> Option<(u32, u32, String)> {
    let mut r = [0u8; 16];
    io::stdin().read_exact(&mut r).ok()?;
    let code = u32::from_le_bytes(r[0..4].try_into().unwrap());
    let crc = u64::from_le_bytes(r[8..16].try_into().unwrap()) as u32;
    let mut last = String::new();
    let mut l = [0u8; 4];
    if io::stdin().read_exact(&mut l).is_ok() {
        let n = (u32::from_le_bytes(l) as usize).min(MAX_PATH_LENGTH);
        let mut b = vec![0u8; n];
        if io::stdin().read_exact(&mut b).is_ok() {
            last = String::from_utf8_lossy(&b)
                .chars()
                .map(|c| if c.is_control() || c == '"' { '_' } else { c })
                .collect();
        }
    }
    Some((code, crc, last))
}

fn fail_with_code(code: u32, last: &str) -> ! {
    fail(format!(
        "file copy failed: {} (code {code}){}",
        errno_text(code),
        if last.is_empty() {
            String::new()
        } else {
            format!("; last file: \"{last}\"")
        }
    ))
}

/// A write failed: report the receiver's own reason if it sent one, as
/// Qubes's qfile-agent does (wait_for_result before exit), so the outcome
/// doesn't depend on whether the refusal arrived before our last write.
fn receiver_stopped(out: &mut Out) -> ! {
    // drop whatever is still buffered, without trying to write it again
    let w = std::mem::replace(&mut out.w, io::BufWriter::with_capacity(0, io::stdout()));
    let _ = w.into_parts();
    match read_result() {
        Some((code, _, last)) if code != 0 => fail_with_code(code, &last),
        _ => fail("the receiver stopped reading"),
    }
}

fn fail(m: impl std::fmt::Display) -> ! {
    eprintln!("qfile-agent: {m}");
    std::process::exit(1)
}

fn header(md: &fs::Metadata, kind: u32, name: &str, filelen: u64) -> Header {
    Header {
        namelen: name.len() as u32 + 1,
        mode: kind | (md.mode() & 0o7777),
        filelen,
        atime: md.atime() as u32,
        atime_nsec: md.atime_nsec() as u32,
        mtime: md.mtime() as u32,
        mtime_nsec: md.mtime_nsec() as u32,
    }
}

fn send_one(out: &mut Out, path: &str) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    let ft = md.file_type();
    let named = |out: &mut Out, h: Header| -> io::Result<()> {
        out.put(&h.to_bytes())?;
        out.put(path.as_bytes())?;
        out.put(&[0])
    };
    if ft.is_symlink() {
        let target = fs::read_link(path)?;
        let t = target.to_string_lossy().into_owned();
        named(out, header(&md, S_IFLNK, path, t.len() as u64))?;
        out.put(t.as_bytes())?;
    } else if ft.is_dir() {
        named(out, header(&md, S_IFDIR, path, 0))?;
        let mut names: Vec<String> = fs::read_dir(path)?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "." && n != "..")
            .collect();
        names.sort();
        for n in names {
            send_one(out, &format!("{path}/{n}"))?;
        }
        // directory metadata again, so its times are set after its contents
        named(out, header(&md, S_IFDIR, path, 0))?;
    } else if ft.is_file() {
        let mut f = fs::File::open(path)?;
        named(out, header(&md, S_IFREG, path, md.len()))?;
        let mut left = md.len();
        let mut buf = vec![0u8; 65536];
        while left > 0 {
            let n = f.read(&mut buf[..(left.min(65536) as usize)])?;
            if n == 0 {
                return Err(io::Error::other(format!("{path} shrank while sending")));
            }
            out.put(&buf[..n])?;
            left -= n as u64;
        }
    } else {
        eprintln!("qfile-agent: skipping {path}: not a file, directory or symlink");
    }
    Ok(())
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    args.retain(|a| a != "--" && a != "--ignore-symlinks");
    if args.is_empty() {
        fail("usage: qfile-agent <file or directory>...");
    }
    let cwd = std::env::current_dir().unwrap_or_else(|e| fail(e));
    let mut out = Out {
        w: io::BufWriter::with_capacity(65536, io::stdout()),
        crc: Crc::new(),
        bytes: 0,
        broken: false,
    };
    for a in &args {
        let a = a.trim_end_matches('/');
        let p = cwd.join(a);
        let base = p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| fail(format!("bad path {a}")));
        let dir = p
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| cwd.clone());
        std::env::set_current_dir(&dir).unwrap_or_else(|e| fail(format!("{}: {e}", dir.display())));
        if let Err(e) = send_one(&mut out, &base) {
            if out.broken {
                receiver_stopped(&mut out);
            }
            fail(format!("{a}: {e}"));
        }
    }
    let end = Header {
        namelen: 0,
        mode: 0,
        filelen: 0,
        atime: 0,
        atime_nsec: 0,
        mtime: 0,
        mtime_nsec: 0,
    };
    if out.put(&end.to_bytes()).and_then(|_| out.flush()).is_err() {
        receiver_stopped(&mut out);
    }
    let sent = out.crc.value();
    let (code, crc, last) = read_result()
        .unwrap_or_else(|| fail("no result from the receiving qube (refused, or it failed)"));
    if code != 0 {
        fail_with_code(code, &last);
    }
    if crc != sent {
        fail(format!(
            "file transfer failed: checksum mismatch ({crc:08x} received, {sent:08x} sent)"
        ));
    }
    eprintln!(
        "qfile-agent: sent {} bytes, checksum {sent:08x} confirmed",
        out.bytes
    );
}
