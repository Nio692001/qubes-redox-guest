//! Detach a PCI device from a Redox Qubes VM.
//!
//! Closing xhcid's PCI channel lets pcid disable bus mastering, memory and I/O
//! decoding, MSI, and MSI-X before Qubes reassigns the device.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead};
use std::path::Path;
use std::thread;
use std::time::Duration;

const CHILD_DRIVERS: &[&str] = &["usbscsid", "usbhidd", "usbhubd"];
const XHCID: &str = "xhcid";
const WAIT_POLLS: usize = 50;
const POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bdf {
    segment: u16,
    bus: u8,
    device: u8,
    function: u8,
}

impl Bdf {
    fn pci_scheme_name(self) -> String {
        format!(
            "{:04x}--{:02x}--{:02x}.{}",
            self.segment, self.bus, self.device, self.function
        )
    }

    fn xhci_scheme_name(self) -> String {
        format!(
            "usb.pci-{:04x}-{:02x}-{:02x}.{}_xhci",
            self.segment, self.bus, self.device, self.function
        )
    }
}

fn pci_scheme_name(bdf: Bdf) -> String {
    bdf.pci_scheme_name()
}

fn xhci_scheme_name(bdf: Bdf) -> String {
    bdf.xhci_scheme_name()
}

fn parse_hex(input: &str, len: usize) -> Result<u16, String> {
    if input.len() != len || !input.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("expected {len} hexadecimal digit(s)"));
    }
    u16::from_str_radix(input, 16).map_err(|_| "invalid hexadecimal number".to_string())
}

/// Parse the five standard PCI and Qubes BDF spellings used by this helper.
fn parse_bdf(input: &str) -> Result<Bdf, String> {
    if input.is_empty() || !input.is_ascii() {
        return Err("PCI BDF is empty or not ASCII".into());
    }
    let (location, function) = input
        .split_once('.')
        .ok_or_else(|| "PCI BDF must include .function".to_string())?;
    if function.len() != 1 {
        return Err("PCI function must be one hexadecimal digit".into());
    }
    let function = parse_hex(function, 1)? as u8;
    if function > 7 {
        return Err("PCI function must be between 0 and 7".into());
    }

    let (segment, bus, device) = if location.len() == 5
        && (location.as_bytes()[2] == b'_' || location.as_bytes()[2] == b':')
    {
        (
            0,
            parse_hex(&location[..2], 2)? as u8,
            parse_hex(&location[3..], 2)? as u8,
        )
    } else if location.len() == 10
        && (location.as_bytes()[4] == b':' || location.as_bytes()[4] == b'_')
        && (location.as_bytes()[7] == b':' || location.as_bytes()[7] == b'_')
        && location.as_bytes()[4] == location.as_bytes()[7]
    {
        (
            parse_hex(&location[..4], 4)?,
            parse_hex(&location[5..7], 2)? as u8,
            parse_hex(&location[8..10], 2)? as u8,
        )
    } else if location.len() == 12
        && &location[4..6] == "--"
        && &location[8..10] == "--"
    {
        (
            parse_hex(&location[..4], 4)?,
            parse_hex(&location[6..8], 2)? as u8,
            parse_hex(&location[10..12], 2)? as u8,
        )
    } else {
        return Err("unsupported PCI BDF format".into());
    };

    let device = if device <= 0x1f {
        device
    } else {
        return Err("PCI device must be between 0 and 31".into());
    };
    Ok(Bdf {
        segment,
        bus,
        device,
        function,
    })
}

fn wait_for_disappearance(
    max_polls: usize,
    interval: Duration,
    mut is_present: impl FnMut() -> bool,
    mut pause: impl FnMut(Duration),
) -> bool {
    for _ in 0..max_polls {
        if !is_present() {
            return true;
        }
        pause(interval);
    }
    !is_present()
}

fn detach_flow(
    pci_present: impl FnOnce() -> bool,
    usb_present: impl FnOnce() -> bool,
    mut stop: impl FnMut(&str) -> Result<(), String>,
    wait: impl FnOnce(usize, Duration) -> bool,
) -> Result<(), String> {
    if !pci_present() {
        log::info!("PCI device is already detached");
        return Ok(());
    }
    if !usb_present() {
        log::info!("USB scheme is already absent");
        return Ok(());
    }

    for service in CHILD_DRIVERS.iter().copied().chain(std::iter::once(XHCID)) {
        stop(service)?;
    }
    if wait(WAIT_POLLS, POLL_INTERVAL) {
        Ok(())
    } else {
        Err("timed out waiting for the xHCI USB scheme to disappear".into())
    }
}

/// Extract the executable basename from a `/scheme/sys/context` NAME entry
/// (e.g. `xhcid`, `/usr/lib/drivers/xhcid`, or `file:/usr/lib/drivers/xhcid`).
fn process_basename(raw_name: &str) -> &str {
    let after_slash = raw_name.rsplit('/').next().unwrap_or(raw_name);
    after_slash.rsplit(':').next().unwrap_or(after_slash)
}

/// Find unique user-space PIDs matching `target` in `/scheme/sys/context` output.
fn find_pids_in_context(context_text: &str, target: &str, self_pid: i32) -> Vec<i32> {
    let mut pids = BTreeSet::new();
    for line in context_text.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 11 {
            continue;
        }
        let Ok(pid) = fields[0].parse::<i32>() else {
            continue;
        };
        if pid <= 1 || pid == self_pid {
            continue;
        }
        let stat = fields[3];
        if stat.starts_with('K') || stat.contains('Z') {
            continue;
        }
        let Some(&raw_name) = fields.last() else {
            continue;
        };
        if process_basename(raw_name) == target {
            pids.insert(pid);
        }
    }
    pids.into_iter().collect()
}

fn stop_process(name: &str) -> Result<(), String> {
    let context_text = fs::read_to_string("/scheme/sys/context")
        .map_err(|e| format!("reading /scheme/sys/context for {name}: {e}"))?;
    let self_pid = std::process::id() as i32;
    let pids = find_pids_in_context(&context_text, name, self_pid);
    for pid in pids {
        let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Err(format!("kill -TERM {pid} ({name}): {err}"));
            }
        }
    }
    Ok(())
}

fn run_detach(bdf: Bdf) -> Result<(), String> {
    let pci_path = format!("/scheme/pci/{}", pci_scheme_name(bdf));
    let usb_path = format!("/scheme/{}", xhci_scheme_name(bdf));

    let result = detach_flow(
        || Path::new(&pci_path).exists(),
        || Path::new(&usb_path).exists(),
        stop_process,
        |polls, interval| {
            wait_for_disappearance(
                polls,
                interval,
                || Path::new(&usb_path).exists(),
                thread::sleep,
            )
        },
    );
    if result.is_ok() && Path::new(&pci_path).exists() {
        log::info!("PCI detach requested for {}", pci_scheme_name(bdf));
    }
    result
}

fn first_line_from_stdin() -> Result<String, String> {
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("reading PCI BDF from stdin: {e}"))?;
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(line)
}

fn main() {
    common::setup_logging(
        "xen",
        "qubes-detach-pci",
        "qubes-detach-pci",
        common::output_level(),
        common::file_level(),
    );
    let mut parse_only = false;
    let mut argument = None;
    for arg in std::env::args().skip(1) {
        if arg == "--parse-only" && !parse_only {
            parse_only = true;
        } else if argument.is_none() {
            argument = Some(arg);
        } else {
            log::error!("invalid PCI BDF: unexpected extra argument");
            std::process::exit(2);
        }
    }
    let input = match argument {
        Some(arg) => Ok(arg),
        None => match std::env::var("QREXEC_SERVICE_ARGUMENT") {
            Ok(arg) => Ok(arg),
            Err(std::env::VarError::NotPresent) => first_line_from_stdin(),
            Err(std::env::VarError::NotUnicode(_)) => {
                Err("QREXEC_SERVICE_ARGUMENT is not valid Unicode".into())
            }
        },
    };
    let result = input.and_then(|input| parse_bdf(&input));
    match result {
        Ok(bdf) if parse_only => {
            println!("{}", pci_scheme_name(bdf));
        }
        Ok(bdf) => match run_detach(bdf) {
            Ok(()) => return,
            Err(error) => {
                log::error!("PCI detach failed: {error}");
                std::process::exit(1);
            }
        },
        Err(error) => {
            log::error!("invalid PCI BDF: {error}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_all_supported_bdf_formats() {
        for input in [
            "02_1f.7",
            "02:1f.7",
            "1234:02:1f.7",
            "1234_02_1f.7",
            "1234--02--1f.7",
        ] {
            assert_eq!(
                parse_bdf(input),
                Ok(Bdf {
                    segment: if input.starts_with("02") { 0 } else { 0x1234 },
                    bus: 2,
                    device: 0x1f,
                    function: 7,
                }),
                "{input}"
            );
        }
    }

    #[test]
    fn formats_canonical_scheme_names() {
        let bdf = parse_bdf("1234:ab:1d.3").unwrap();
        assert_eq!(pci_scheme_name(bdf), "1234--ab--1d.3");
        assert_eq!(xhci_scheme_name(bdf), "usb.pci-1234-ab-1d.3_xhci");
    }

    #[test]
    fn rejects_empty_malformed_and_malicious_bdfs() {
        for input in [
            "",
            "/",
            "../02_01.0",
            "02_01.0/../../x",
            "02_01.0;touch",
            "02_01.0$(id)",
            "02_01.0`id`",
            "02_01.g",
            "02_20.0",
            "02_01.8",
            "02_01.",
            "0x02_01.0",
            "12345:02:01.0",
            "1234:02_01.0",
            "02:1:0.0",
        ] {
            assert!(parse_bdf(input).is_err(), "unexpectedly accepted {input:?}");
        }
    }

    #[test]
    fn stops_usb_drivers_before_xhcid_then_waits() {
        let mut stopped = Vec::new();
        let result = detach_flow(
            || true,
            || true,
            |name| {
                stopped.push(name.to_string());
                Ok(())
            },
            |polls, interval| {
                assert_eq!(polls, WAIT_POLLS);
                assert_eq!(interval, POLL_INTERVAL);
                true
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            stopped,
            vec![
                "usbscsid".to_string(),
                "usbhidd".to_string(),
                "usbhubd".to_string(),
                "xhcid".to_string(),
            ]
        );
    }

    #[test]
    fn skips_process_stops_if_device_is_already_detached() {
        let mut stopped = false;
        assert_eq!(
            detach_flow(
                || false,
                || true,
                |_| {
                    stopped = true;
                    Ok(())
                },
                |_, _| true,
            ),
            Ok(())
        );
        assert!(!stopped);
    }

    #[test]
    fn finds_matching_user_pids_from_sys_context() {
        let ctx = "\
PID   EUID  EGID  STAT  CPU   AFFINITY   ACTTIME     SCHTIME     PRIVATE SHARED  NAME
0     0     0     KR+   0     0          00:00:01.00 00:00:01.00 0 B     0 B     [kmain]
1     0     0     UB    0     0          00:00:00.10 00:00:00.10 40 KB   0 B     init
42    0     0     UB    0     0          00:00:00.05 00:00:00.05 128 KB  4 KB    /usr/lib/drivers/xhcid
42    0     0     US    1     all        00:00:00.01 00:00:00.01 128 KB  4 KB    xhcid
43    0     0     UB    0     all        00:00:00.02 00:00:00.02 64 KB   0 B     file:/usr/lib/drivers/usbscsid
44    0     0     UZ    0     all        00:00:00.00 00:00:00.00 0 B     0 B     xhcid
45    0     0     UB    0     all        00:00:00.00 00:00:00.00 32 KB   0 B     xhcid-helper
99    0     0     UR+   0     all        00:00:00.00 00:00:00.00 32 KB   0 B     xhcid
";
        // Deduplicates multi-threaded PID 42, skips zombie PID 44, skips self_pid 99, skips non-exact match 45.
        assert_eq!(find_pids_in_context(ctx, "xhcid", 99), vec![42]);
        assert_eq!(find_pids_in_context(ctx, "usbscsid", 99), vec![43]);
        assert_eq!(find_pids_in_context(ctx, "usbhidd", 99), Vec::<i32>::new());
    }

    #[test]
    fn bounded_wait_succeeds_when_entry_disappears_and_times_out_if_present() {
        let mut polls = 0;
        let mut pauses = 0;
        assert!(wait_for_disappearance(
            5,
            Duration::from_millis(100),
            || {
                polls += 1;
                polls < 3
            },
            |duration| {
                assert_eq!(duration, Duration::from_millis(100));
                pauses += 1;
            },
        ));
        assert_eq!((polls, pauses), (3, 2));

        let mut timeout_polls = 0;
        let mut timeout_pauses = 0;
        assert!(!wait_for_disappearance(
            4,
            Duration::from_millis(100),
            || {
                timeout_polls += 1;
                true
            },
            |_| timeout_pauses += 1,
        ));
        assert_eq!((timeout_polls, timeout_pauses), (5, 4));
    }
}
