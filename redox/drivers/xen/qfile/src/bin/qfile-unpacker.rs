//! qfile-unpacker: receive the Qubes file copy stream on stdin into
//! ~/QubesIncoming/<source qube>/ (HOME, as set by qrexec-agent) and report the result on stdout
//! (Redox version of Qubes's qfile-unpacker, run by the qubes.Filecopy service).
//!
//! Names are checked as Qubes does in spirit: relative, no empty, "." or ".."
//! components, and (without --allow-all-names) only printable ASCII. Existing
//! files are never overwritten (EEXIST). Symlinks are accepted only with a
//! relative target that stays inside the copied tree.
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, UNIX_EPOCH};

use qfile::*;

struct In {
    r: io::BufReader<io::Stdin>,
    crc: Crc,
}

impl In {
    fn get(&mut self, b: &mut [u8]) -> io::Result<()> {
        self.r.read_exact(b)?;
        self.crc.update(b);
        Ok(())
    }
}

fn check_name(untrusted_name: &str, all_names: bool) -> Result<(), u32> {
    if untrusted_name.is_empty() || untrusted_name.starts_with('/') {
        return Err(EINVAL);
    }
    if untrusted_name
        .split('/')
        .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err(EINVAL);
    }
    if !all_names && untrusted_name.chars().any(|c| !(' '..='~').contains(&c)) {
        return Err(EILSEQ);
    }
    Ok(())
}

/// A relative symlink target that, from the link's directory, stays inside the copy.
fn check_link(untrusted_name: &str, untrusted_target: &str) -> Result<(), u32> {
    if untrusted_target.is_empty() || untrusted_target.starts_with('/') {
        return Err(EINVAL);
    }
    let mut depth = untrusted_name.matches('/').count() as i64; // directories above the link inside the copy
    for c in untrusted_target.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return Err(EINVAL);
                }
            }
            _ => depth += 1,
        }
    }
    Ok(())
}

/// Every directory above `name` must be a real directory, not a symlink: links are created as
/// leaves only and never followed, so no chain of links can lead a write outside the copy.
fn check_parents(name: &str) -> Result<(), u32> {
    let mut prefix = String::new();
    let comps: Vec<&str> = name.split('/').collect();
    for c in &comps[..comps.len() - 1] {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(c);
        match fs::symlink_metadata(&prefix) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return Err(EINVAL),
            Err(_) => return Err(EIO),
        }
    }
    Ok(())
}

fn set_times(path: &str, h: &Header) {
    if let Ok(f) = fs::File::options()
        .write(true)
        .open(path)
        .or_else(|_| fs::File::open(path))
    {
        let t = UNIX_EPOCH + Duration::new(h.mtime as u64, h.mtime_nsec.min(999_999_999));
        let a = UNIX_EPOCH + Duration::new(h.atime as u64, h.atime_nsec.min(999_999_999));
        let _ = f.set_times(fs::FileTimes::new().set_modified(t).set_accessed(a));
    }
}

/// optional receiver limits, as Linux's qfile-unpacker takes them for updates
/// (UPDATES_MAX_BYTES / UPDATES_MAX_FILES); unset means no limit, as on Linux for user copies.
fn limit(var: &str) -> Option<u64> {
    std::env::var(var).ok().and_then(|v| v.trim().parse().ok())
}

const EDQUOT: u32 = 122;

fn unpack(
    inp: &mut In,
    all_names: bool,
    last: &mut String,
    files: &mut u64,
    bytes: &mut u64,
) -> Result<(), u32> {
    let (max_bytes, max_files) = (limit("UPDATES_MAX_BYTES"), limit("UPDATES_MAX_FILES"));
    loop {
        let mut hb = [0u8; HDR];
        if inp.get(&mut hb).is_err() {
            return Err(EREMOTEIO);
        }
        let h = Header::from_bytes(&hb);
        if h.namelen == 0 {
            return Ok(());
        }
        if h.namelen as usize > MAX_PATH_LENGTH {
            return Err(EINVAL);
        }
        let mut nb = vec![0u8; h.namelen as usize];
        inp.get(&mut nb).map_err(|_| EREMOTEIO)?;
        let name = String::from_utf8(nb.split(|&c| c == 0).next().unwrap_or(&[]).to_vec())
            .map_err(|_| EILSEQ)?;
        *last = name.clone();
        check_name(&name, all_names)?;
        check_parents(&name)?;
        if max_files.is_some_and(|m| *files + 1 > m) {
            return Err(EDQUOT);
        }
        match h.mode & S_IFMT {
            S_IFDIR => {
                let existing = fs::symlink_metadata(&name);
                if let Ok(m) = &existing {
                    if !m.file_type().is_dir() {
                        return Err(EEXIST);
                    }
                } else {
                    fs::create_dir(&name).map_err(|e| {
                        if e.kind() == io::ErrorKind::AlreadyExists {
                            EEXIST
                        } else {
                            EIO
                        }
                    })?;
                }
                let _ = fs::set_permissions(
                    &name,
                    fs::Permissions::from_mode((h.mode & 0o777) | 0o700),
                );
                set_times(&name, &h);
            }
            S_IFREG => {
                if max_bytes.is_some_and(|m| bytes.saturating_add(h.filelen) > m) {
                    return Err(EDQUOT); // before the file is made
                }
                let mut f = fs::File::options()
                    .write(true)
                    .create_new(true)
                    .open(&name)
                    .map_err(|e| {
                        if e.kind() == io::ErrorKind::AlreadyExists {
                            EEXIST
                        } else {
                            EIO
                        }
                    })?;
                let mut left = h.filelen;
                let mut buf = vec![0u8; 65536];
                while left > 0 {
                    let n = left.min(65536) as usize;
                    inp.get(&mut buf[..n]).map_err(|_| EREMOTEIO)?;
                    f.write_all(&buf[..n]).map_err(|_| EIO)?;
                    left -= n as u64;
                }
                drop(f);
                let _ = fs::set_permissions(&name, fs::Permissions::from_mode(h.mode & 0o777));
                set_times(&name, &h);
                *files += 1;
                *bytes += h.filelen;
            }
            S_IFLNK => {
                if h.filelen as usize > MAX_PATH_LENGTH {
                    return Err(EINVAL);
                }
                let mut tb = vec![0u8; h.filelen as usize];
                inp.get(&mut tb).map_err(|_| EREMOTEIO)?;
                let target = String::from_utf8(tb).map_err(|_| EILSEQ)?;
                check_link(&name, &target)?;
                std::os::unix::fs::symlink(&target, &name).map_err(|e| {
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        EEXIST
                    } else {
                        EIO
                    }
                })?;
            }
            _ => return Err(EINVAL),
        }
    }
}

fn main() {
    let all_names = std::env::args().any(|a| a == "--allow-all-names" || a == "allow-all-names");
    let remote = std::env::var("QREXEC_REMOTE_DOMAIN").unwrap_or_default();
    if remote.is_empty() || remote.contains('/') || remote.starts_with('.') {
        eprintln!("qfile-unpacker: no or bad QREXEC_REMOTE_DOMAIN");
        std::process::exit(1);
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "/home/root".into()); // Redox: root's home
    let dir = format!("{home}/QubesIncoming/{remote}");
    if let Err(e) = fs::create_dir_all(&dir).and_then(|_| std::env::set_current_dir(&dir)) {
        eprintln!("qfile-unpacker: {dir}: {e}");
        std::process::exit(1);
    }
    let mut inp = In {
        r: io::BufReader::with_capacity(65536, io::stdin()),
        crc: Crc::new(),
    };
    let (mut last, mut files, mut bytes) = (String::new(), 0u64, 0u64);
    let code = match unpack(&mut inp, all_names, &mut last, &mut files, &mut bytes) {
        Ok(()) => 0,
        Err(c) => c,
    };
    let mut o = io::stdout();
    let _ = o.write_all(&result_bytes(code, inp.crc.value(), &last));
    let _ = o.flush();
    eprintln!(
        "qfile-unpacker: {files} files, {bytes} bytes into {dir}: {}",
        errno_text(code)
    );
    std::process::exit(if code == 0 { 0 } else { 1 });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_name_refuses_absolute_dot_and_empty_components() {
        for n in [
            "", "/etc/x", "a//b", "./a", "a/./b", "../a", "a/..", "a/../b",
        ] {
            assert_eq!(check_name(n, false), Err(EINVAL), "{n:?}");
        }
        assert_eq!(check_name("dir/file.txt", false), Ok(()));
        assert_eq!(check_name("a\nb", false), Err(EILSEQ));
        assert_eq!(check_name("é", false), Err(EILSEQ));
        assert_eq!(check_name("é", true), Ok(()));
    }

    #[test]
    fn check_link_keeps_targets_inside_the_copy_lexically() {
        assert_eq!(check_link("link", "a.txt"), Ok(()));
        assert_eq!(check_link("sub/uplink", "../a.txt"), Ok(()));
        assert_eq!(check_link("link", "../x"), Err(EINVAL));
        assert_eq!(check_link("link", "/etc/passwd"), Err(EINVAL));
        assert_eq!(check_link("link", ""), Err(EINVAL));
        // The lexical check alone lets this one through; check_parents stops the write (Q1).
        assert_eq!(check_link("d/up", "../l1/.."), Ok(()));
    }

    // the chained-symlink attack, on a real directory tree. The only test here
    // that changes the working directory, so it runs alone in this binary.
    #[test]
    fn check_parents_refuses_a_write_through_a_symlinked_directory() {
        let base = std::env::temp_dir().join(format!("qfile-q1-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("evil/d")).unwrap();
        std::os::unix::fs::symlink(".", base.join("evil/l1")).unwrap();
        std::os::unix::fs::symlink("../l1/..", base.join("evil/d/up")).unwrap();
        let old = std::env::current_dir().unwrap();
        std::env::set_current_dir(&base).unwrap();
        let attack = check_parents("evil/d/up/ESCAPED.txt");
        let normal = check_parents("evil/d/ok.txt");
        let missing = check_parents("evil/nope/x.txt");
        std::env::set_current_dir(old).unwrap();
        let _ = fs::remove_dir_all(&base);
        assert_eq!(attack, Err(EINVAL));
        assert_eq!(normal, Ok(()));
        assert_eq!(missing, Err(EIO));
    }
}
