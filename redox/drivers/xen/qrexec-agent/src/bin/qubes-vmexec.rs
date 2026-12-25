//! qubes-vmexec: the qubes.VMExec service (qvm-run --no-shell). The service
//! argument is the command line, encoded as Qubes's qubesagent/vmexec.py does:
//! parts split by '+', bytes as "-HH" (capital hex), a literal '-' as "--",
//! otherwise only [a-zA-Z0-9._]. Decodes it and runs the command in place of
//! this process, so stdin, stdout, stderr and the exit code are the command's.
//! Two exceptions, both for the Qubes updater: its `tar -xzf A -C D` is unpacked here
//! (Redox's tar has no gzip and no hard links), and its Python agent call runs qubes-update-agent
//! instead while the qube has no /usr/bin/python3.
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::process::Command;

fn decode_part(part: &str) -> Result<Vec<u8>, String> {
    let b = part.as_bytes();
    if !b
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == b'.' || *c == b'_' || *c == b'-')
    {
        return Err("illegal characters found".into());
    }
    let hex = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'-' {
            out.push(b[i]);
            i += 1;
        } else if b.get(i + 1) == Some(&b'-') {
            out.push(b'-');
            i += 2;
        } else {
            match (
                b.get(i + 1).and_then(|&c| hex(c)),
                b.get(i + 2).and_then(|&c| hex(c)),
            ) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                }
                _ => return Err("'-' can be used only in '-HH' or '--'".into()),
            }
        }
    }
    Ok(out)
}

fn decode(arg: &str) -> Result<Vec<Vec<u8>>, String> {
    arg.split('+').map(decode_part).collect()
}

/// The Qubes updater's one call into the qube: `/usr/bin/python3 <dir>/agent/entrypoint.py ...`
/// (Qubes 4.3: `/run/qubes-update/agent/entrypoint.py`, seen on the bench), absolute.
/// The directory is the updater's choice, so only the suffix is matched: any such call, from
/// whoever may call qubes.VMExec here (dom0 by policy, which can already run anything as
/// root), gets the native agent, which ignores the script and its arguments.
fn updater_call(cmd: &[Vec<u8>]) -> bool {
    cmd.len() >= 2
        && cmd[0] == b"/usr/bin/python3"
        && cmd[1].starts_with(b"/")
        && cmd[1].ends_with(b"/agent/entrypoint.py")
}

/// The updater's other call Redox's tar cannot do: `tar -xzf <dir>/<name>.tar.gz -C <dir>`
/// (Redox's tar knows only `xf`, `cf` and `tf`, without gzip). Exactly that form: an
/// absolute archive path ending in .tar.gz whose own directory is the absolute destination.
/// Returns (archive, directory).
fn updater_untar(cmd: &[Vec<u8>]) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    use std::os::unix::ffi::OsStrExt;
    if cmd.len() != 5 || cmd[0] != b"tar" || cmd[1] != b"-xzf" || cmd[3] != b"-C" {
        return None;
    }
    let archive = std::path::Path::new(std::ffi::OsStr::from_bytes(&cmd[2]));
    let dir = std::path::Path::new(std::ffi::OsStr::from_bytes(&cmd[4]));
    let ok = archive.is_absolute()
        && dir.is_absolute()
        && cmd[2].ends_with(b".tar.gz")
        && archive.parent() == Some(dir);
    ok.then(|| (archive.to_path_buf(), dir.to_path_buf()))
}

/// The updater's agent archive is a few hundred KiB; refuse anything that unpacks larger.
const MAX_UNTAR_BYTES: u64 = 64 << 20;

/// Exit code for a program that could not be started, as for the main exec below.
fn launch_code(kind: std::io::ErrorKind) -> i32 {
    if kind == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

/// gunzip `archive` (all members, at most `MAX_UNTAR_BYTES`) in memory and unpack it into
/// `dir` with `extract_tar`. Redox's own tar cannot do this: it has no gzip and panics on
/// hard links, which the updater's archive (Python's shutil.make_archive) contains.
/// Returns 0; a broken, oversized, unsafe or unreadable archive, or a missing `dir`, is an
/// error.
fn untar_gz(archive: &std::path::Path, dir: &std::path::Path) -> std::io::Result<i32> {
    use std::io::Read;
    let src = std::fs::File::open(archive)?;
    if !dir.is_dir() {
        return Err(std::io::Error::other(format!("{}: not a directory", dir.display())));
    }
    let mut data = Vec::new();
    flate2::read::MultiGzDecoder::new(src)
        .take(MAX_UNTAR_BYTES + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_UNTAR_BYTES {
        return Err(std::io::Error::other("archive unpacks to more than 64 MiB"));
    }
    extract_tar(&data, dir)?;
    Ok(0)
}

fn bad(what: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, format!("tar: {what}"))
}

/// A NUL-terminated header field as UTF-8.
fn field_str(f: &[u8]) -> std::io::Result<String> {
    let end = f.iter().position(|&b| b == 0).unwrap_or(f.len());
    String::from_utf8(f[..end].to_vec()).map_err(|_| bad("name is not UTF-8"))
}

/// An octal header number (spaces and NULs around it ignored); base-256 is refused.
fn field_octal(f: &[u8]) -> std::io::Result<u64> {
    if f.first().is_some_and(|b| b & 0x80 != 0) {
        return Err(bad("base-256 numbers are not supported"));
    }
    let t: String = field_str(f)?.trim_matches(|c: char| c == ' ' || c == '\0').into();
    if t.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(&t, 8).map_err(|_| bad(format!("bad number {t:?}")))
}

/// An archive path made safe: relative, only normal components ("." dropped), not empty.
fn safe_rel(name: &str) -> std::io::Result<std::path::PathBuf> {
    use std::path::Component;
    let p = std::path::Path::new(name);
    if p.is_absolute() {
        return Err(bad(format!("absolute path {name:?}")));
    }
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(x) => out.push(x),
            Component::CurDir => {}
            _ => return Err(bad(format!("unsafe path {name:?}"))),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(bad("empty path"));
    }
    Ok(out)
}

/// `dest/rel`, after checking that no existing component is a symlink (or, before the last,
/// a non-directory) and creating missing parent directories (and the last one if `dir`).
fn place(dest: &std::path::Path, rel: &std::path::Path, dir: bool) -> std::io::Result<std::path::PathBuf> {
    let comps: Vec<_> = rel.components().collect();
    let mut cur = dest.to_path_buf();
    for (i, c) in comps.iter().enumerate() {
        cur.push(c);
        let last = i + 1 == comps.len();
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(bad(format!("{} is a symlink", cur.display())))
            }
            Ok(m) if (!last || dir) && !m.is_dir() => {
                return Err(bad(format!("{} is not a directory", cur.display())))
            }
            Ok(m) if last && !dir && !m.is_file() => {
                return Err(bad(format!("{} is not a regular file", cur.display())))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !last || dir {
                    std::fs::create_dir(&cur)?;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(cur)
}

fn write_file(path: &std::path::Path, body: &[u8], mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    std::io::Write::write_all(&mut f, body)?;
    f.set_permissions(std::fs::Permissions::from_mode(mode & 0o777))
}

/// Unpack a tar archive (ustar, with PAX 'x' and GNU 'L'/'K' long-name headers; PAX global
/// 'g' headers are ignored) into
/// `dest`. Regular files, directories and hard links only (a hard link is written as a copy
/// of a file already unpacked from this archive, and the copies count against the same 64 MiB
/// as file bodies); symlinks, devices and anything else are
/// refused, as are absolute paths, ".." and paths through an existing symlink. Modes keep
/// only the 0777 bits; directory modes are set after their contents. A "./" root entry is
/// ignored.
fn extract_tar(data: &[u8], dest: &std::path::Path) -> std::io::Result<()> {
    let mut pos = 0usize;
    let (mut next_name, mut next_link): (Option<String>, Option<String>) = (None, None);
    let mut dirs: Vec<(std::path::PathBuf, u32)> = Vec::new();
    // Files this archive unpacked (relative paths): the only valid hard-link sources.
    let mut unpacked: std::collections::HashSet<std::path::PathBuf> = Default::default();
    // Bytes written so far, file bodies and hard-link copies together.
    let mut written: u64 = 0;
    let mut charge = |n: usize| -> std::io::Result<()> {
        written = written.saturating_add(n as u64);
        if written > MAX_UNTAR_BYTES {
            return Err(bad("archive writes more than 64 MiB"));
        }
        Ok(())
    };
    loop {
        let h = data.get(pos..pos + 512).ok_or_else(|| bad("truncated archive"))?;
        pos += 512;
        if h.iter().all(|&b| b == 0) {
            // Directory modes last, deepest first, so a read-only directory still got its
            // children; a directory listed twice keeps its last mode; 0000 applies too.
            use std::os::unix::fs::PermissionsExt;
            let mut last: std::collections::BTreeMap<std::path::PathBuf, u32> = Default::default();
            for (d, mode) in dirs {
                last.insert(d, mode);
            }
            let mut order: Vec<_> = last.into_iter().collect();
            order.sort_by_key(|(d, _)| std::cmp::Reverse(d.components().count()));
            for (d, mode) in order {
                std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode & 0o777))?;
            }
            return Ok(());
        }
        let stored = field_octal(&h[148..156])?;
        let sum: u64 = h
            .iter()
            .enumerate()
            .map(|(i, &b)| if (148..156).contains(&i) { 32 } else { u64::from(b) })
            .sum();
        if stored != sum {
            return Err(bad("header checksum mismatch"));
        }
        let size = usize::try_from(field_octal(&h[124..136])?).map_err(|_| bad("entry too large"))?;
        let body = data.get(pos..pos.checked_add(size).ok_or_else(|| bad("entry too large"))?)
            .ok_or_else(|| bad("truncated entry"))?;
        pos += size.div_ceil(512) * 512;
        let typ = h[156];
        // A pending long name or link (PAX x, GNU L/K) belongs to the next file entry, not
        // to another extension header, so these are taken only for file entries.
        let mut name = || -> std::io::Result<String> {
            Ok(match next_name.take() {
                Some(n) => n,
                None => {
                    let base = field_str(&h[0..100])?;
                    let prefix = if &h[257..262] == b"ustar" { field_str(&h[345..500])? } else { String::new() };
                    if prefix.is_empty() { base } else { format!("{prefix}/{base}") }
                }
            })
        };
        let mode = field_octal(&h[100..108])? as u32;
        match typ {
            b'x' => {
                let text = std::str::from_utf8(body).map_err(|_| bad("PAX header is not UTF-8"))?;
                let mut rest = text;
                while !rest.is_empty() {
                    let (len, _) = rest.split_once(' ').ok_or_else(|| bad("bad PAX record"))?;
                    let n: usize = len.parse().map_err(|_| bad("bad PAX record length"))?;
                    // A record holds at least its length, a space and a newline (
                    // shorter lengths panicked here, and 0 would never advance).
                    if n <= len.len() + 1 {
                        return Err(bad("bad PAX record length"));
                    }
                    let rec = rest.get(..n).ok_or_else(|| bad("bad PAX record length"))?;
                    let kv = rec
                        .get(len.len() + 1..)
                        .and_then(|r| r.strip_suffix('\n'))
                        .ok_or_else(|| bad("bad PAX record"))?;
                    if let Some((k, v)) = kv.split_once('=') {
                        match k {
                            "path" => next_name = Some(v.to_string()),
                            "linkpath" => next_link = Some(v.to_string()),
                            _ => {}
                        }
                    }
                    rest = &rest[n..];
                }
            }
            // Global PAX headers carry nothing this unpacker uses (paths, links): ignored.
            b'g' => {}
            b'L' => next_name = Some(field_str(body)?),
            b'K' => next_link = Some(field_str(body)?),
            b'0' | 0 | b'7' => {
                let n = name()?;
                next_link = None;
                let rel = safe_rel(&n)?;
                charge(body.len())?;
                write_file(&place(dest, &rel, false)?, body, mode)?;
                unpacked.insert(rel);
            }
            b'5' => {
                let n = name()?;
                next_link = None;
                // The archive's own root ("./" or "."): nothing to create.
                if std::path::Path::new(&n).components().all(|c| c == std::path::Component::CurDir) {
                    continue;
                }
                dirs.push((place(dest, &safe_rel(&n)?, true)?, mode));
            }
            b'1' => {
                let n = name()?;
                let link = match next_link.take() {
                    Some(l) => l,
                    None => field_str(&h[157..257])?,
                };
                let name = n;
                // The source must be a file this archive unpacked, reached through no symlink
                // (place checks every component), never a file that was already in dest.
                let src_rel = safe_rel(&link)?;
                if !unpacked.contains(&src_rel) {
                    return Err(bad(format!("hard link to {link:?}, not unpacked from this archive")));
                }
                let src = place(dest, &src_rel, false)?;
                let m = std::fs::symlink_metadata(&src)
                    .map_err(|_| bad(format!("hard link to missing {link:?}")))?;
                if !m.file_type().is_file() {
                    return Err(bad(format!("hard link to non-file {link:?}")));
                }
                charge(usize::try_from(m.len()).unwrap_or(usize::MAX))?;
                use std::os::unix::fs::PermissionsExt;
                let content = std::fs::read(&src)?;
                let rel = safe_rel(&name)?;
                write_file(&place(dest, &rel, false)?, &content, m.permissions().mode())?;
                unpacked.insert(rel);
            }
            other => {
                let n = name().unwrap_or_default();
                return Err(bad(format!("unsupported entry type {:?} for {n:?}", other as char)));
            }
        }
    }
}

/// Redox's answer to that call while there is no Python (see qubes-update-agent).
const UPDATE_AGENT: &str = "/usr/bin/qubes-update-agent";

/// Use the native agent only for the updater's call and only when /usr/bin/python3 is known
/// to be absent; a lookup error runs the call as given (it then fails or runs Python).
/// If Python is installed or removed meanwhile, the call goes to whichever was seen here.
fn use_native_agent(cmd: &[Vec<u8>], python: std::io::Result<bool>) -> bool {
    updater_call(cmd) && matches!(python, Ok(false))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        eprintln!("This service requires exactly one argument");
        std::process::exit(1);
    }
    let cmd = match decode(&args[1]) {
        Ok(c) if !c.is_empty() && !c[0].is_empty() => c,
        Ok(_) => {
            eprintln!("Decode error: empty command");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("Decode error: {e}");
            std::process::exit(1);
        }
    };
    if let Some((archive, dir)) = updater_untar(&cmd) {
        std::process::exit(match untar_gz(&archive, &dir) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("qubes-vmexec: tar -xzf {}: {e}", archive.display());
                1
            }
        });
    }
    let cmd = if use_native_agent(&cmd, std::path::Path::new("/usr/bin/python3").try_exists()) {
        std::iter::once(UPDATE_AGENT.as_bytes().to_vec())
            .chain(cmd.into_iter().skip(2))
            .collect()
    } else {
        cmd
    };
    let mut it = cmd.into_iter().map(OsString::from_vec);
    let prog = it.next().unwrap();
    let err = Command::new(&prog).args(it).exec();
    eprintln!("qubes-vmexec: {}: {err}", prog.to_string_lossy());
    std::process::exit(launch_code(err.kind()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(parts: &[&str]) -> Vec<Vec<u8>> {
        parts.iter().map(|p| p.as_bytes().to_vec()).collect()
    }

    #[test]
    fn recognises_only_the_updaters_tar_form() {
        let ok = v(&["tar", "-xzf", "/tmp/d/vmupdate.tar.gz", "-C", "/tmp/d"]);
        assert_eq!(
            updater_untar(&ok),
            Some(("/tmp/d/vmupdate.tar.gz".into(), "/tmp/d".into()))
        );
        for bad in [
            v(&["tar", "-xzf", "/tmp/other/a.tar.gz", "-C", "/tmp/d"]),
            v(&["tar", "-xzf", "/tmp/d/a.tar.gz", "-C", "d"]),
            v(&["tar", "-xzf", "/tmp/d/a.tar.gz", "-C", ""]),
            v(&["tar", "-xzf", "/tmp/d/a.tar.gz"]),
            v(&["tar", "-xf", "/tmp/d/a.tar.gz", "-C", "/tmp/d"]),
            v(&["tar", "-xzf", "/tmp/d/a.tar", "-C", "/tmp/d"]),
            v(&["tar", "-xzf", "/tmp/d/a.tar.gz", "-C", "/tmp/d", "x"]),
            v(&["/bin/tar", "-xzf", "/tmp/d/a.tar.gz", "-C", "/tmp/d"]),
            v(&["tar", "-xzf", "a.tar.gz", "-C", "/tmp/d"]),
        ] {
            assert_eq!(updater_untar(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn untar_gz_extracts_with_plain_tar() {
        let d = std::env::temp_dir().join(format!("vmexec-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src/vmupdate/agent")).unwrap();
        std::fs::write(d.join("src/vmupdate/agent/entrypoint.py"), "print(1)\n").unwrap();
        let tgz = d.join("vmupdate.tar.gz");
        assert!(Command::new("tar")
            .args(["-czf", tgz.to_str().unwrap(), "-C", d.join("src").to_str().unwrap(), "vmupdate"])
            .status()
            .unwrap()
            .success());
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        assert_eq!(untar_gz(&tgz, &out).unwrap(), 0);
        assert_eq!(
            std::fs::read_to_string(out.join("vmupdate/agent/entrypoint.py")).unwrap(),
            "print(1)\n"
        );
        // The temporary .tar is gone, and a broken archive fails.
        assert!(std::fs::read_dir(&out).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tar")));
        std::fs::write(d.join("bad.tar.gz"), "not gzip").unwrap();
        assert!(untar_gz(&d.join("bad.tar.gz"), &out).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        // A new directory of our own (create_dir fails if it exists): never delete someone else's.
        for i in 0..1000 {
            let d = std::env::temp_dir().join(format!("vmexec-{tag}-{}-{i}", std::process::id()));
            if std::fs::create_dir(&d).is_ok() {
                return d;
            }
        }
        panic!("no scratch directory");
    }

    fn tar_of(d: &std::path::Path) -> Vec<u8> {
        std::fs::create_dir_all(d.join("src/vmupdate")).unwrap();
        std::fs::write(d.join("src/vmupdate/f"), "x").unwrap();
        let t = d.join("plain.tar");
        assert!(Command::new("tar")
            .args(["-cf", t.to_str().unwrap(), "-C", d.join("src").to_str().unwrap(), "vmupdate"])
            .status()
            .unwrap()
            .success());
        std::fs::read(&t).unwrap()
    }

    #[test]
    fn leftover_temp_files_are_kept_and_do_not_block() {
        let d = scratch("keep");
        let keep = d.join(format!(".qubes-vmexec-{}-0-0.tar", std::process::id()));
        std::fs::write(&keep, "keep").unwrap();
        // A missing archive fails before any temporary file exists; the leftover is kept.
        assert!(untar_gz(&d.join("missing.tar.gz"), &d).is_err());
        let gz = d.join("a.tar.gz");
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut e, &tar_of(&d)).unwrap();
        std::fs::write(&gz, e.finish().unwrap()).unwrap();
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join(format!(".qubes-vmexec-{}-0-0.tar", std::process::id())), "old").unwrap();
        assert_eq!(untar_gz(&gz, &out).unwrap(), 0);
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "keep");
        assert_eq!(
            std::fs::read_to_string(out.join(format!(".qubes-vmexec-{}-0-0.tar", std::process::id()))).unwrap(),
            "old"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn multi_member_gzip_is_read_whole() {
        let d = scratch("multi");
        let tar = tar_of(&d);
        // Split inside the first member's header block, so the second member carries the
        // rest of the headers and the file data: a first-member-only decoder cannot pass.
        let (a, b) = tar.split_at(100);
        let mut gz = Vec::new();
        for part in [a, b] {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            std::io::Write::write_all(&mut e, part).unwrap();
            gz.extend(e.finish().unwrap());
        }
        std::fs::write(d.join("m.tar.gz"), gz).unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        assert_eq!(untar_gz(&d.join("m.tar.gz"), &out).unwrap(), 0);
        assert_eq!(std::fs::read_to_string(out.join("vmupdate/f")).unwrap(), "x");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn oversized_or_missing_destination_fails_and_cleans_up() {
        let d = scratch("big");
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut e, &vec![0u8; (MAX_UNTAR_BYTES + 1) as usize]).unwrap();
        std::fs::write(d.join("big.tar.gz"), e.finish().unwrap()).unwrap();
        assert!(untar_gz(&d.join("big.tar.gz"), &d).is_err());
        assert!(untar_gz(&d.join("big.tar.gz"), &d.join("nope")).is_err());
        assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".qubes-vmexec-")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn exactly_the_limit_is_accepted_by_the_size_check() {
        let d = scratch("edge");
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut e, &vec![0u8; MAX_UNTAR_BYTES as usize]).unwrap();
        std::fs::write(d.join("edge.tar.gz"), e.finish().unwrap()).unwrap();
        // 64 MiB of zeros passes the size check; tar then sees an empty archive.
        let r = untar_gz(&d.join("edge.tar.gz"), &d);
        assert!(r.is_ok(), "{r:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    // A raw ustar header block for hostile-archive tests.
    fn hdr(name: &str, typeflag: u8, size: usize, link: &str) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        h[156] = typeflag;
        h[157..157 + link.len()].copy_from_slice(link.as_bytes());
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        h
    }
    fn archive(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut a: Vec<u8> = entries.concat();
        a.extend(vec![0u8; 1024]);
        a
    }

    #[test]
    fn extracts_python_make_archive_with_hard_links() {
        // What the updater sends: shutil.make_archive(gztar), here with a hard link and a long path.
        let d = scratch("py");
        let py = r#"
import os, shutil, sys
d = sys.argv[1]; s = os.path.join(d, "src", "vmupdate", "agent")
deep = os.path.join(s, "source", "a" * 60, "b" * 60)
os.makedirs(deep)
open(os.path.join(s, "entrypoint.py"), "w").write("print(1)\n")
open(os.path.join(deep, "long.py"), "w").write("x\n")
os.link(os.path.join(s, "entrypoint.py"), os.path.join(s, "same.py"))
shutil.make_archive(os.path.join(d, "agent"), "gztar", root_dir=os.path.join(d, "src"), base_dir="vmupdate")
"#;
        assert!(Command::new("python3").args(["-c", py, d.to_str().unwrap()]).status().unwrap().success());
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        assert_eq!(untar_gz(&d.join("agent.tar.gz"), &out).unwrap(), 0);
        let a = out.join("vmupdate/agent");
        assert_eq!(std::fs::read_to_string(a.join("entrypoint.py")).unwrap(), "print(1)\n");
        assert_eq!(std::fs::read_to_string(a.join("same.py")).unwrap(), "print(1)\n");
        let deep = a.join("source").join("a".repeat(60)).join("b".repeat(60));
        assert_eq!(std::fs::read_to_string(deep.join("long.py")).unwrap(), "x\n");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn refuses_hostile_entries() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("dotdot", archive(&[hdr("../evil", b'0', 0, "")])),
            ("inner-dotdot", archive(&[hdr("a/../../evil", b'0', 0, "")])),
            ("absolute", archive(&[hdr("/tmp/evil", b'0', 0, "")])),
            ("symlink", archive(&[hdr("s", b'2', 0, "/etc")])),
            ("hardlink-out", archive(&[hdr("h", b'1', 0, "../../etc/passwd")])),
            ("hardlink-missing", archive(&[hdr("h", b'1', 0, "nothere")])),
            ("device", archive(&[hdr("c", b'3', 0, "")])),
            ("truncated", hdr("f", b'0', 100, "")),
        ];
        for (what, a) in cases {
            let d = scratch("bad");
            let out = d.join("out");
            std::fs::create_dir(&out).unwrap();
            assert!(extract_tar(&a, &out).is_err(), "{what}");
            assert!(!d.join("evil").exists() && !std::path::Path::new("/tmp/evil").exists(), "{what}");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn never_writes_through_an_existing_symlink() {
        let d = scratch("sym");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::create_dir(d.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(d.join("elsewhere"), out.join("dir")).unwrap();
        std::os::unix::fs::symlink(d.join("elsewhere/f"), out.join("f")).unwrap();
        let mut body = b"data".to_vec();
        body.resize(512, 0);
        for name in ["dir/x", "f"] {
            let a = archive(&[hdr(name, b'0', 4, ""), body.clone()]);
            assert!(extract_tar(&a, &out).is_err(), "{name}");
        }
        assert!(std::fs::read_dir(d.join("elsewhere")).unwrap().next().is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn root_dot_directory_entry_is_ignored() {
        let d = scratch("dot");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let mut body = b"hi".to_vec();
        body.resize(512, 0);
        let a = archive(&[hdr("./", b'5', 0, ""), hdr("./a/f", b'0', 2, ""), body]);
        extract_tar(&a, &out).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("a/f")).unwrap(), "hi");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn long_name_then_long_link_both_apply() {
        let d = scratch("ll");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let long = format!("{}/target", "t".repeat(120));
        let lname = format!("{}/link", "l".repeat(120));
        let block = |s: &str| {
            let mut b = s.as_bytes().to_vec();
            b.push(0);
            b.resize(b.len().div_ceil(512) * 512, 0);
            b
        };
        let mut body = b"data".to_vec();
        body.resize(512, 0);
        let a = archive(&[
            hdr("././@LongLink", b'L', long.len() + 1, ""), block(&long),
            hdr("short-ignored", b'0', 4, ""), body,
            hdr("././@LongLink", b'L', lname.len() + 1, ""), block(&lname),
            hdr("././@LongLink", b'K', long.len() + 1, ""), block(&long),
            hdr("x", b'1', 0, "y"),
        ]);
        extract_tar(&a, &out).unwrap();
        assert_eq!(std::fs::read_to_string(out.join(&lname)).unwrap(), "data");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn directory_modes_are_applied() {
        let d = scratch("dmode");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let mut h = hdr("sub/", b'5', 0, "");
        h[100..108].copy_from_slice(b"0000700\0");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut body = b"z".to_vec();
        body.resize(512, 0);
        extract_tar(&archive(&[h, hdr("sub/f", b'0', 1, ""), body]), &out).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(out.join("sub")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::read_to_string(out.join("sub/f")).unwrap(), "z");
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn with_mode(mut h: Vec<u8>, mode: &[u8; 8]) -> Vec<u8> {
        h[100..108].copy_from_slice(mode);
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        h
    }

    #[test]
    fn directory_modes_deepest_first_last_wins_and_zero_applies() {
        let d = scratch("dmode2");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        // Child listed before its read-only parent; parent listed twice (last mode wins);
        // a 0000 directory.
        let a = archive(&[
            with_mode(hdr("p/c/", b'5', 0, ""), b"0000755\0"),
            with_mode(hdr("p/", b'5', 0, ""), b"0000700\0"),
            with_mode(hdr("p/", b'5', 0, ""), b"0000500\0"),
            with_mode(hdr("z/", b'5', 0, ""), b"0000000\0"),
        ]);
        extract_tar(&a, &out).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let m = |p: &str| std::fs::metadata(out.join(p)).unwrap().permissions().mode() & 0o777;
        assert_eq!((m("p/c"), m("p"), m("z")), (0o755, 0o500, 0o000));
        for p in ["p", "z"] {
            std::fs::set_permissions(out.join(p), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn modes_lose_setuid() {
        let d = scratch("mode");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let mut h = hdr("f", b'0', 0, "");
        h[100..108].copy_from_slice(b"0004755\0");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        extract_tar(&archive(&[h]), &out).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(out.join("f")).unwrap().permissions().mode() & 0o7777, 0o755);
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn b64(s: &str) -> Vec<u8> {
        // Minimal base64 decoder for the reviewers' reproducers.
        let t = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u32, 0);
        for c in s.bytes().filter(|c| *c != b'=') {
            acc = (acc << 6) | t.iter().position(|x| *x == c).unwrap() as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }

    #[test]
    fn short_pax_records_are_errors_not_panics() {
        // Reproducers from the three-provider fuzz (Claude, Antigravity).
        for (who, gz) in [
            ("claude", "H4sIAAAAAAAC/ytIrGCgNTAAAjMTE6ziEGCCJm5iaGLEoEB7lwFBaXFJYhHDiAWGChVcDKNgxII0OthBOP8boYkbm5iZMigYjOZ/moOMzNE8MApGwSgYBSMRAAD2EYRVAAwAAA=="),
            ("antigravity", "H4sIAAAAAAAC/ytgoD0wAAIzExOs4hBggiZubG5qyKBQQQe3MZQWlyQWAa1kGJnAQKGCi2EUjIJRMApGwYgDABXQGUsACAAA"),
        ] {
            let d = scratch("pax");
            std::fs::write(d.join("a.tar.gz"), b64(gz)).unwrap();
            let r = std::panic::catch_unwind(|| untar_gz(&d.join("a.tar.gz"), &d));
            assert!(matches!(r, Ok(Err(_))), "{who}: {r:?}");
            std::fs::remove_dir_all(&d).unwrap();
        }
        for body in ["0 x\n", "1 \n", "00002 \n", "3 a\n"] {
            let d = scratch("pax2");
            let mut b = body.as_bytes().to_vec();
            b.resize(512, 0);
            let a = archive(&[hdr("pax", b'x', body.len(), ""), b]);
            let r = std::panic::catch_unwind(|| extract_tar(&a, &d));
            assert!(matches!(r, Ok(Err(_))), "{body:?}: {r:?}");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn hard_links_only_to_files_from_this_archive() {
        // Antigravity's reproducer: dest/sub -> outside dir, link entry copies sub/secret.txt.
        let d = scratch("hl");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::create_dir(d.join("outside")).unwrap();
        std::fs::write(d.join("outside/secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(d.join("outside"), out.join("sub")).unwrap();
        std::fs::write(d.join("hl.tar.gz"), b64("H4sIAAAAAAAC/ysuyc9JzWOgKTAAAjMTE6ziUIAmbm5qZMCgYFhcmqRfnJpclFqiV1JRQhvHlRaXJBYxoLlgFIyCUTAKhj8AAI/CgP0ABgAA")).unwrap();
        assert!(untar_gz(&d.join("hl.tar.gz"), &out).is_err());
        assert!(!out.join("stolen").exists());
        // A pre-existing file in dest (not from the archive) is not a valid link source either.
        std::fs::write(out.join("pre"), "pre").unwrap();
        assert!(extract_tar(&archive(&[hdr("copy", b'1', 0, "pre")]), &out).is_err());
        assert!(!out.join("copy").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn hard_link_copies_count_against_the_limit() {
        let d = scratch("amp");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        // One 1 MiB file and 100 links would write 101 MiB: over the 64 MiB total, refused.
        let size = 1 << 20;
        let mut entries = vec![hdr("big", b'0', size, ""), vec![0u8; size]];
        for i in 0..100 {
            entries.push(hdr(&format!("l{i}"), b'1', 0, "big"));
        }
        assert!(extract_tar(&archive(&entries), &out).is_err());
        let written: u64 = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
        assert!(written <= MAX_UNTAR_BYTES, "{written}");
        // A few links stay fine.
        let out2 = d.join("out2");
        std::fs::create_dir(&out2).unwrap();
        let mut ok = vec![hdr("f", b'0', 3, ""), { let mut b = b"abc".to_vec(); b.resize(512, 0); b }];
        ok.push(hdr("g", b'1', 0, "f"));
        extract_tar(&archive(&ok), &out2).unwrap();
        assert_eq!(std::fs::read_to_string(out2.join("g")).unwrap(), "abc");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn launch_failure_codes() {
        assert_eq!(launch_code(std::io::ErrorKind::NotFound), 127);
        assert_eq!(launch_code(std::io::ErrorKind::PermissionDenied), 126);
    }

    #[test]
    fn native_agent_only_when_python_is_surely_absent() {
        let call = v(&["/usr/bin/python3", "/tmp/x/vmupdate/agent/entrypoint.py"]);
        let other = v(&["/usr/bin/python3", "-c", "1"]);
        assert!(use_native_agent(&call, Ok(false)));
        assert!(!use_native_agent(&call, Ok(true)));
        // A lookup error is not proof of absence: run the call as given.
        assert!(!use_native_agent(&call, Err(std::io::Error::other("EIO"))));
        assert!(!use_native_agent(&other, Ok(false)));
    }

    #[test]
    fn recognises_only_the_qubes_updater_call() {
        // The exact call the Qubes 4.3 updater made on an Intel test machine.
        assert!(updater_call(&v(&["/usr/bin/python3", "/run/qubes-update/agent/entrypoint.py", "--log", "INFO", "--show-output", "--no-progress"])));
        assert!(!updater_call(&v(&["/usr/bin/python3", "run/qubes-update/agent/entrypoint.py"])));
        assert!(!updater_call(&v(&["/usr/bin/python3", "/run/qubes-update/xagent/entrypoint.py"])));
        assert!(updater_call(&v(&["/usr/bin/python3", "/run/qubes-update/vmupdate/agent/entrypoint.py", "--log", "INFO"])));
        assert!(updater_call(&v(&["/usr/bin/python3", "/tmp/x/vmupdate/agent/entrypoint.py"])));
        assert!(!updater_call(&v(&["/usr/bin/python3"])));
        assert!(!updater_call(&v(&["/usr/bin/python3", "-c", "print(1)"])));
        assert!(!updater_call(&v(&["python3", "/tmp/x/vmupdate/agent/entrypoint.py"])));
        assert!(!updater_call(&v(&["/usr/bin/python3", "/tmp/x/entrypoint.py"])));
        assert!(!updater_call(&v(&["/bin/sh", "/tmp/x/vmupdate/agent/entrypoint.py"])));
    }
    #[test]
    fn qubes_cases() {
        assert_eq!(
            decode("echo+Hello").unwrap(),
            vec![b"echo".to_vec(), b"Hello".to_vec()]
        );
        assert_eq!(
            decode("echo+").unwrap(),
            vec![b"echo".to_vec(), b"".to_vec()]
        );
        assert_eq!(decode("echo+Hello-20world").unwrap()[1], b"Hello world");
        assert_eq!(decode("-0A-0D").unwrap()[0], b"\n\r");
        assert_eq!(decode("-2Fbin-2Fls").unwrap()[0], b"/bin/ls");
        assert_eq!(decode("ls+--la").unwrap()[1], b"-la");
        assert_eq!(decode("ls+---61").unwrap()[1], b"-a");
        assert_eq!(decode("ls+----help").unwrap()[1], b"--help");
        for bad in [
            "illegal/slash",
            "illegal-singledash",
            "smalletters-0a-0d",
            "incompletebyte-A",
            "incomplete-Abyte",
            "ls+---threeslashes",
        ] {
            assert!(decode(bad).is_err(), "{bad}");
        }
    }
}
