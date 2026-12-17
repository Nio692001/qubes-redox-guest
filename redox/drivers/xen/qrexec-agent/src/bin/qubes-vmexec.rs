//! qubes-vmexec: the qubes.VMExec service (qvm-run --no-shell). The service
//! argument is the command line, encoded as Qubes's qubesagent/vmexec.py does:
//! parts split by '+', bytes as "-HH" (capital hex), a literal '-' as "--",
//! otherwise only [a-zA-Z0-9._]. Decodes it and runs the command in place of
//! this process, so stdin, stdout, stderr and the exit code are the command's.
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
    let mut it = cmd.into_iter().map(OsString::from_vec);
    let prog = it.next().unwrap();
    let err = Command::new(&prog).args(it).exec();
    eprintln!("qubes-vmexec: {}: {err}", prog.to_string_lossy());
    std::process::exit(if err.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    });
}

#[cfg(test)]
mod tests {
    use super::*;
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
