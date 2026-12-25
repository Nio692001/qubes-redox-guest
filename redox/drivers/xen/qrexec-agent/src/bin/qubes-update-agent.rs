//! qubes-update-agent: what a Redox qube runs when the Qubes updater (dom0's
//! qubes-vm-update) asks it to update.
//!
//! The updater copies its Python agent into the qube and runs
//! `/usr/bin/python3 <dir>/agent/entrypoint.py ...` through qubes.VMExec.
//! Redox has no Python, so qubes-vmexec runs this program for that one call instead
//! (only while /usr/bin/python3 does not exist). It answers as the agent does:
//! exit 0 when packages were updated, 100 when there was nothing to update, 24 when
//! the update failed, with its log in /var/log/qubes/qubes-update/update-agent.log.
//!
//! What it updates: only packages installed later from a package repository. The
//! image's own packages (`remote = "local"` in /etc/pkg/packages.toml: the kernel,
//! base, relibc, and also orbital and orbterm, which carry this fork's Qubes fixes)
//! change only with a new tested template image (qvm-template upgrade), never from
//! upstream Redox. The system and protected packages are refused on top of that, as
//! qubes-pkg does.

/// Packages never updated here, whatever their remote: qubes-pkg's system list plus
/// pkg's own protected list.
pub const NEVER: &[&str] = &[
    "base", "base-initfs", "bootloader", "initfs", "installer", "ion", "kernel", "libgcc",
    "libstdcxx", "pkg", "pkgutils", "redoxfs", "relibc",
];

/// Exit codes of the Qubes update agent (vmupdate/agent/source/common/exit_codes.py).
pub const EXIT_OK: i32 = 0;
pub const EXIT_NO_UPDATES: i32 = 100;
pub const EXIT_ERR_VM_UPDATE: i32 = 24;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const PACKAGES: &str = "/etc/pkg/packages.toml";
const LOG_DIR: &str = "/var/log/qubes/qubes-update";
const LOG_FILE: &str = "/var/log/qubes/qubes-update/update-agent.log";

/// The parts of packages.toml used here: name -> (remote, blake3) for every installed
/// package, and the protected list. Anything not in the expected shape is an error, so a
/// damaged database never reads as "nothing to update" or "updated".
struct Database {
    installed: BTreeMap<String, (String, String)>,
    protected: Vec<String>,
}

fn database(text: &str) -> Result<Database, String> {
    let bad = |what: &str| format!("{PACKAGES}: {what}");
    let t: toml::Table = text.parse::<toml::Table>().map_err(|e| bad(&e.to_string()))?;
    let inst = match t.get("installed") {
        Some(toml::Value::Table(inst)) => inst,
        Some(_) => return Err(bad("[installed] is not a table")),
        None => return Err(bad("no [installed] table")),
    };
    let mut installed = BTreeMap::new();
    for (name, v) in inst {
        // Names go to qubes-pkg as arguments: an allow list, [A-Za-z0-9._+-] starting with a
        // letter or digit, so never empty, an option, ".", "..", a path or odd bytes.
        if !name.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
        {
            return Err(bad(&format!("unsafe package name {name:?}")));
        }
        let field = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .ok_or_else(|| bad(&format!("installed.{name}.{k} missing, empty or not a string")))
        };
        installed.insert(name.clone(), (field("remote")?, field("blake3")?));
    }
    let protected = match t.get("protected") {
        None => Vec::new(),
        Some(toml::Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(str::to_string).ok_or_else(|| bad("protected holds a non-string")))
            .collect::<Result<Vec<String>, String>>()?,
        Some(_) => return Err(bad("protected is not an array")),
    };
    Ok(Database { installed, protected })
}

/// Names to update, sorted: installed from a repository (remote not "local"), never a
/// system package (NEVER) or one the database marks protected.
pub fn updatable(text: &str) -> Result<Vec<String>, String> {
    let db = database(text)?;
    Ok(db
        .installed
        .into_iter()
        .filter(|(name, (remote, _))| {
            !remote.is_empty()
                && remote != "local"
                && !NEVER.contains(&name.as_str())
                && !db.protected.contains(name)
        })
        .map(|(name, _)| name)
        .collect())
}

/// EXIT_OK if any package's hash changed between the two packages.toml texts, else
/// EXIT_NO_UPDATES. Either text malformed: an error.
pub fn outcome(before: &str, after: &str) -> Result<i32, String> {
    let hashes = |t: &str| -> Result<BTreeMap<String, String>, String> {
        Ok(database(t)?.installed.into_iter().map(|(n, (_, h))| (n, h)).collect())
    };
    Ok(if hashes(before)? != hashes(after)? { EXIT_OK } else { EXIT_NO_UPDATES })
}

/// Open the agent log for writing, truncated, as root: only a regular file or a new one,
/// with no symlink anywhere in its directory path, never through a symlink. The open is non-blocking and the
/// type is checked on the open file, so a FIFO swapped in between cannot hang the agent, and
/// truncation happens only after that check.
fn open_log(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let refuse = |what: &str| std::io::Error::other(format!("{}: {what}", path.display()));
    let parent = path.parent().ok_or_else(|| refuse("no parent directory"))?;
    // Every directory above the log, not only its parent, must be real.
    for dir in parent.ancestors().filter(|d| !d.as_os_str().is_empty()) {
        let m = fs::symlink_metadata(dir)?;
        if m.file_type().is_symlink() || !m.is_dir() {
            return Err(refuse(&format!("{} is not a real directory", dir.display())));
        }
    }
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let f = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() => {
            fs::OpenOptions::new().write(true).custom_flags(flags).open(path)?
        }
        Ok(_) => return Err(refuse("not a regular file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(flags)
            .open(path)?,
        Err(e) => return Err(e),
    };
    if !f.metadata()?.file_type().is_file() {
        return Err(refuse("not a regular file"));
    }
    f.set_len(0)?;
    Ok(f)
}

/// Writes each line to stdout (the updater shows it) and to the agent log (the updater
/// reads it afterwards).
struct Log(Option<fs::File>);

impl Log {
    fn open() -> Self {
        let _ = fs::create_dir_all(LOG_DIR);
        match open_log(Path::new(LOG_FILE)) {
            Ok(f) => Log(Some(f)),
            Err(e) => {
                eprintln!("qubes-update-agent: {LOG_FILE}: {e}");
                Log(None)
            }
        }
    }
    fn say(&mut self, line: &str) {
        println!("{line}");
        if let Some(f) = &mut self.0 {
            if let Err(e) = writeln!(f, "{line}") {
                eprintln!("qubes-update-agent: {LOG_FILE}: {e}");
                self.0 = None;
            }
        }
    }
}

fn run(log: &mut Log) -> Result<i32, String> {
    let before = fs::read_to_string(PACKAGES).map_err(|e| format!("{PACKAGES}: {e}"))?;
    let names = updatable(&before)?;
    log.say("Redox: the image's own packages (system, orbital, orbterm) update only with a new template (qvm-template upgrade).");
    if names.is_empty() {
        log.say("Redox: no packages installed from a repository; nothing to update.");
        return Ok(EXIT_NO_UPDATES);
    }
    log.say(&format!("Redox: updating {}", names.join(" ")));
    let out = Command::new("qubes-pkg")
        .arg("--yes")
        .arg("update")
        .args(&names)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("qubes-pkg: {e}"))?;
    for line in String::from_utf8_lossy(&out.stdout)
        .lines()
        .chain(String::from_utf8_lossy(&out.stderr).lines())
    {
        log.say(line);
    }
    if !out.status.success() {
        log.say(&format!("Redox: qubes-pkg failed ({})", out.status));
        return Ok(EXIT_ERR_VM_UPDATE);
    }
    let after = fs::read_to_string(PACKAGES).map_err(|e| format!("{PACKAGES}: {e}"))?;
    outcome(&before, &after)
}

fn main() {
    // The updater's own arguments (log level, refresh, cleanup flags) have no Redox meaning.
    let mut log = Log::open();
    let code = run(&mut log).unwrap_or_else(|e| {
        log.say(&format!("Redox: update failed: {e}"));
        EXIT_ERR_VM_UPDATE
    });
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOML: &str = r#"
protected = ["base", "kernel"]

[installed.base]
remote = "local"
blake3 = "aa"

[installed.orbterm]
remote = "local"
blake3 = "bb"

[installed.nano]
remote = "static.redox-os.org"
blake3 = "cc"

[installed.relibc]
remote = "static.redox-os.org"
blake3 = "dd"

[installed.git]
remote = "static.redox-os.org"
blake3 = "ee"
"#;

    #[test]
    fn updates_only_repository_packages_never_system_ones() {
        assert_eq!(updatable(TOML).unwrap(), vec!["git".to_string(), "nano".to_string()]);
    }

    #[test]
    fn nothing_installed_from_a_repository() {
        let t = "[installed.base]\nremote = \"local\"\nblake3 = \"aa\"\n";
        assert!(updatable(t).unwrap().is_empty());
        assert!(updatable("[installed]\n").unwrap().is_empty());
    }

    #[test]
    fn honours_the_protected_list_in_the_database() {
        let t = TOML.replace("protected = [\"base\", \"kernel\"]", "protected = [\"base\", \"kernel\", \"git\"]");
        assert_eq!(updatable(&t).unwrap(), vec!["nano".to_string()]);
    }

    #[test]
    fn malformed_database_is_an_error() {
        // No [installed] table.
        assert!(updatable("protected = []\n").is_err());
        // installed is not a table.
        assert!(updatable("installed = 3\n").is_err());
        // An entry without remote or blake3, or with the wrong type.
        assert!(updatable("[installed.x]\nremote = \"r\"\n").is_err());
        assert!(updatable("[installed.x]\nremote = 1\nblake3 = \"h\"\n").is_err());
        assert!(updatable("protected = \"base\"\n[installed.x]\nremote = \"r\"\nblake3 = \"h\"\n").is_err());
        assert!(outcome(TOML, "[installed.x\n").is_err());
    }

    #[test]
    fn empty_remote_or_hash_is_an_error() {
        assert!(updatable("[installed.x]\nremote = \"\"\nblake3 = \"h\"\n").is_err());
        assert!(updatable("[installed.x]\nremote = \"r\"\nblake3 = \"\"\n").is_err());
    }

    #[test]
    fn log_refuses_a_symlink_and_non_files() {
        let d = std::env::temp_dir().join(format!("ua-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let target = d.join("target");
        fs::write(&target, "keep").unwrap();
        let link = d.join("log");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_log(&link).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        assert!(open_log(&d).is_err());
        let fresh = d.join("fresh.log");
        assert!(open_log(&fresh).is_ok());
        fs::write(&fresh, "old").unwrap();
        assert!(open_log(&fresh).is_ok());
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unsafe_package_names_are_an_error() {
        for name in ["\"--root=/tmp\"", "\"-x\"", "\"\"", "\"a b\"", "\"a/b\"", "\"a\\u0007\"", "\".\"", "\"..\"", "\"_x\"", "\"a:b\"", "\"é\""] {
            let t = format!("[installed.{name}]\nremote = \"r\"\nblake3 = \"h\"\n");
            assert!(updatable(&t).is_err(), "{name}");
        }
        let t = "[installed.\"nano-2.0_x.y+z\"]\nremote = \"r\"\nblake3 = \"h\"\n";
        assert_eq!(updatable(t).unwrap(), vec!["nano-2.0_x.y+z".to_string()]);
    }

    #[test]
    fn log_never_hangs_on_a_fifo_or_follows_a_symlinked_parent() {
        let d = std::env::temp_dir().join(format!("ua-fifo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let fifo = d.join("fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let f2 = fifo.clone();
        std::thread::spawn(move || tx.send(open_log(&f2).is_err()).unwrap());
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
        // A log path whose parent directory is a symlink is refused.
        fs::create_dir(d.join("real")).unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("linkdir")).unwrap();
        assert!(open_log(&d.join("linkdir/x.log")).is_err());
        assert!(!d.join("real/x.log").exists());
        // Nor a symlink further up.
        fs::create_dir(d.join("real/sub")).unwrap();
        assert!(open_log(&d.join("linkdir/sub/y.log")).is_err());
        assert!(!d.join("real/sub/y.log").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn bad_toml_is_an_error() {
        assert!(updatable("[installed.x\n").is_err());
    }

    #[test]
    fn exit_code_from_hashes() {
        let after = TOML.replace("\"cc\"", "\"c2\"");
        assert_eq!(outcome(TOML, &after).unwrap(), EXIT_OK);
        assert_eq!(outcome(TOML, TOML).unwrap(), EXIT_NO_UPDATES);
    }
}
