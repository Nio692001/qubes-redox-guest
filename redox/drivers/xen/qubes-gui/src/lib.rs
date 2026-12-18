//! Shared readiness, display registration, and provider-socket helpers for `qubes-gui`.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;

/// Graphics scheme name registered by `qubes-gui`.
pub const DISPLAY_SCHEME: &str = "display.qubes";

/// Whether `display.qubes` registers as an early boot framebuffer in `inputd`.
/// Regular displays (`false`) trigger handoff in `inputd` away from `vesad`'s early VGA
/// framebuffer on HVM boots.
pub const DISPLAY_IS_EARLY_FB: bool = false;

/// Unix domain socket path where `orbital-qubes` connects as window provider.
pub const PROVIDER_SOCKET: &str = "/var/run/qubes/qubes-gui";

/// Upstream Orbital binary path.
pub const ORBITAL_BIN: &str = "/usr/bin/orbital";

/// Qubes-mode Orbital binary path.
pub const ORBITAL_QUBES_BIN: &str = "/usr/bin/orbital-qubes";

/// Font file required by `OrbitalScheme::new` (`orbfont::Font::find(Some("Sans"), None, None)`).
pub const ORBITAL_SANS_FONT: &str = "/usr/share/fonts/Sans/Fira/Regular.ttf";

/// Desktop mode available to `qubes-gui-session` inside a Redox qube.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopMode {
    /// Stay on the text console (`fbcond` / whole-screen `qubes-gui` window).
    ConsoleOnly,
    /// Start `orbital-qubes` so each Redox window maps to its own Qubes window.
    OrbitalQubes,
    /// Start upstream `orbital` inside the whole-screen Qubes window.
    OrbitalDesktop,
}

fn path_under(root: &Path, abs: &str) -> bool {
    root.join(abs.trim_start_matches('/')).exists()
}

/// Inspect binaries and font assets under `root` to choose the desktop mode.
/// Both `orbital-qubes` and upstream `orbital` require `ORBITAL_SANS_FONT` (`orbdata`),
/// while `orbital-qubes` ships with the image and does not depend on `/usr/bin/orbital`.
pub fn detect_desktop_mode_at(root: &Path) -> DesktopMode {
    let has_sans_font = path_under(root, ORBITAL_SANS_FONT);
    if !has_sans_font {
        return DesktopMode::ConsoleOnly;
    }

    if path_under(root, ORBITAL_QUBES_BIN) {
        DesktopMode::OrbitalQubes
    } else if path_under(root, ORBITAL_BIN) {
        DesktopMode::OrbitalDesktop
    } else {
        DesktopMode::ConsoleOnly
    }
}

/// Choose the desktop mode using the live root filesystem (`/`).
pub fn detect_desktop_mode() -> DesktopMode {
    detect_desktop_mode_at(Path::new("/"))
}

/// Return `true` when `qubes-gui` should wait for `orbital-qubes` before mapping the whole screen.
/// Returns `false` if the provider listener failed to bind or `OrbitalQubes` is unavailable.
pub fn should_wait_for_provider_at(root: &Path, listener_ready: bool) -> bool {
    listener_ready && detect_desktop_mode_at(root) == DesktopMode::OrbitalQubes
}

/// Return `true` when `qubes-gui` should wait for `orbital-qubes` on the live root filesystem.
pub fn should_wait_for_provider(listener_ready: bool) -> bool {
    should_wait_for_provider_at(Path::new("/"), listener_ready)
}

/// Return `true` when an Orbital desktop session is expected to register `/scheme/orbital`.
pub fn desktop_installed() -> bool {
    detect_desktop_mode() != DesktopMode::ConsoleOnly
}

/// Explain why `detect_desktop_mode_at(root)` fell back to `DesktopMode::ConsoleOnly`, or `None`
/// when a desktop binary and its required Sans font asset are both present.
pub fn console_only_reason_at(root: &Path) -> Option<&'static str> {
    if detect_desktop_mode_at(root) != DesktopMode::ConsoleOnly {
        return None;
    }

    let has_bin = path_under(root, ORBITAL_QUBES_BIN) || path_under(root, ORBITAL_BIN);
    let has_font = path_under(root, ORBITAL_SANS_FONT);
    match (has_bin, has_font) {
        (true, false) => Some(
            "Orbital font asset (/usr/share/fonts/Sans/Fira/Regular.ttf) is missing (qubes-pkg install orbdata)",
        ),
        (false, true) => {
            Some("Orbital binary is not installed (qubes-pkg install orbital orbterm orbutils)")
        }
        (false, false) => Some(
            "Orbital and its font assets are not installed (qubes-pkg install orbital orbdata orbterm orbutils)",
        ),
        (true, true) => None,
    }
}

/// Explain why the live root filesystem fell back to `DesktopMode::ConsoleOnly`.
pub fn console_only_reason() -> Option<&'static str> {
    console_only_reason_at(Path::new("/"))
}

fn bind_provider_listener_with_chmod<F>(path: &Path, set_mode: F) -> io::Result<UnixListener>
where
    F: FnOnce(&Path, fs::Permissions) -> io::Result<()>,
{
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(path)?;
    if let Err(err) = set_mode(path, fs::Permissions::from_mode(0o600)) {
        drop(listener);
        let _ = fs::remove_file(path);
        return Err(err);
    }
    Ok(listener)
}

/// Create parent directories, remove any stale socket file, bind `path`, and fail closed unless
/// root-only `0600` permissions are applied.
pub fn bind_provider_listener(path: &Path) -> io::Result<UnixListener> {
    bind_provider_listener_with_chmod(path, |p, perms| fs::set_permissions(p, perms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "qubes-gui-test-{label}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn touch(&self, abs: &str) {
            let p = self.0.join(abs.trim_start_matches('/'));
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("create parent dir");
            }
            fs::write(&p, b"test").expect("write fixture file");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn display_registration_uses_regular_display_qubes() {
        assert_eq!(DISPLAY_SCHEME, "display.qubes");
        assert!(
            !DISPLAY_IS_EARLY_FB,
            "display.qubes must register as a regular display (early = false) so inputd hands off from vesad in HVM"
        );
    }

    #[test]
    fn detect_desktop_mode_requires_sans_font_and_prefers_orbital_qubes() {
        let cases = [
            (true, false, false, DesktopMode::ConsoleOnly),
            (true, true, false, DesktopMode::ConsoleOnly),
            (true, true, true, DesktopMode::OrbitalQubes),
            (true, false, true, DesktopMode::OrbitalQubes),
            (false, true, true, DesktopMode::OrbitalDesktop),
            (false, false, true, DesktopMode::ConsoleOnly),
            (false, true, false, DesktopMode::ConsoleOnly),
            (false, false, false, DesktopMode::ConsoleOnly),
        ];

        for (idx, (has_qubes, has_orbital, has_font, expected)) in cases.into_iter().enumerate() {
            let root = TempDir::new(&format!("mode-{idx}"));
            if has_qubes {
                root.touch(ORBITAL_QUBES_BIN);
            }
            if has_orbital {
                root.touch(ORBITAL_BIN);
            }
            if has_font {
                root.touch(ORBITAL_SANS_FONT);
            }
            assert_eq!(
                detect_desktop_mode_at(root.path()),
                expected,
                "case {idx}: qubes={has_qubes} orbital={has_orbital} font={has_font}"
            );
        }
    }

    #[test]
    fn should_wait_for_provider_requires_ready_listener() {
        let root = TempDir::new("wait-listener");
        root.touch(ORBITAL_QUBES_BIN);
        root.touch(ORBITAL_BIN);
        root.touch(ORBITAL_SANS_FONT);

        assert!(!should_wait_for_provider_at(root.path(), false));
        assert!(should_wait_for_provider_at(root.path(), true));

        let console_root = TempDir::new("wait-console");
        console_root.touch(ORBITAL_QUBES_BIN);
        assert!(!should_wait_for_provider_at(console_root.path(), true));
    }

    #[test]
    fn bind_provider_listener_creates_parent_replaces_stale_sets_0600_and_accepts_concurrently() {
        let root = TempDir::new("bind");
        let missing_parent_sock = root.path().join("missing/sub/qubes-gui");
        let listener1 = bind_provider_listener(&missing_parent_sock).expect("bind with missing parent");
        drop(listener1);

        let sock_path = root.path().join("var/run/qubes/qubes-gui");
        fs::create_dir_all(sock_path.parent().unwrap()).expect("create sock parent dir");
        fs::write(&sock_path, b"stale").expect("create stale file before bind");
        let listener = bind_provider_listener(&sock_path).expect("bind replacing stale file");
        let mode = fs::metadata(&sock_path)
            .expect("stat bound socket")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        let client_path = sock_path.clone();
        let client_thread = std::thread::spawn(move || {
            let mut client = UnixStream::connect(&client_path).expect("connect to pre-bound socket");
            client.write_all(b"ping").expect("client write");
        });

        let (mut server, _) = listener.accept().expect("accept client");
        let mut buf = [0u8; 4];
        server.read_exact(&mut buf).expect("server read");
        assert_eq!(&buf, b"ping");
        client_thread.join().expect("join client thread");
    }

    #[test]
    fn bind_provider_listener_fails_closed_and_unlinks_socket_when_chmod_fails() {
        let root = TempDir::new("chmod-fail");
        let sock_path = root.path().join("var/run/qubes/qubes-gui");
        let res = bind_provider_listener_with_chmod(&sock_path, |_, _| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected chmod failure",
            ))
        });
        assert!(res.is_err(), "chmod failure must fail closed");
        assert!(
            !sock_path.exists(),
            "socket path must be unlinked when chmod fails"
        );
    }

    #[test]
    fn bind_provider_listener_rejects_directory_path() {
        let root = TempDir::new("dir-err");
        let dir_path = root.path().join("not-a-socket");
        fs::create_dir_all(&dir_path).expect("create directory");
        assert!(
            bind_provider_listener(&dir_path).is_err(),
            "binding a directory path must return an error"
        );
    }

    #[test]
    fn console_only_reason_distinguishes_missing_font_binary_and_both() {
        let cases = [
            (true, false, false, Some(("font", true))),
            (true, true, false, Some(("font", true))),
            (false, true, false, Some(("font", true))),
            (false, false, true, Some(("binary", false))),
            (false, false, false, Some(("not installed", true))),
            (true, true, true, None),
            (true, false, true, None),
            (false, true, true, None),
        ];

        for (idx, (has_qubes, has_orbital, has_font, expected)) in cases.into_iter().enumerate() {
            let root = TempDir::new(&format!("reason-{idx}"));
            if has_qubes {
                root.touch(ORBITAL_QUBES_BIN);
            }
            if has_orbital {
                root.touch(ORBITAL_BIN);
            }
            if has_font {
                root.touch(ORBITAL_SANS_FONT);
            }

            let actual = console_only_reason_at(root.path());
            match expected {
                None => assert_eq!(actual, None, "case {idx} should not be console-only"),
                Some((needle, _)) => {
                    let msg = actual.unwrap_or_else(|| {
                        panic!("case {idx}: expected console-only reason, got None")
                    });
                    assert!(
                        msg.contains(needle),
                        "case {idx}: expected reason containing {needle:?}, got {msg:?}"
                    );
                    if !has_font && (has_qubes || has_orbital) {
                        assert!(
                            msg.contains("orbdata") && !msg.contains("Orbital binary"),
                            "case {idx}: font-only gap should cite orbdata/font rather than missing Orbital binary: {msg:?}"
                        );
                    }
                    if has_font && !has_qubes && !has_orbital {
                        assert!(
                            !msg.contains("orbdata"),
                            "case {idx}: binary-only gap should not claim orbdata font is missing: {msg:?}"
                        );
                    }
                }
            }
        }
    }
}
