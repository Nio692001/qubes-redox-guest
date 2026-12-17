//! The `xenbus` scheme: one shared xenstore connection for all Xen drivers.
//!
//! - `read/<path>`   read the value (a small file)
//! - `list/<path>`   the children of <path>, one per line
//! - `write/<path>`  writing sets the value
//! - `clear/<path>`  opening sets the value to the empty string
//! - `watch/<path>`  reading gives 8 bytes: how many times <path> (or anything
//!                   under it) changed since the watch was set. Xenstore fires
//!                   once right away, so a new watch reads 1. A watch handle
//!                   works with event queues: it turns readable on each change.
//!
//! Paths are as xenstore takes them: relative ones are under this domain's
//! home (/local/domain/<id>/), absolute ones start with '/'.
use std::collections::BTreeMap;

use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::FpathWriter;
use syscall::error::*;
use syscall::schemev2::NewFdFlags;
use syscall::MODE_CHR;

use crate::xs::{Xenstore, XsError};

const SCHEME_ROOT_ID: usize = 1;

enum Handle {
    Data(Vec<u8>),
    Write(String),
    /// Writing sets the node's permissions: entries such as "n5 r0", space separated.
    Perms(String),
    Watch {
        path: String,
        token: String,
        count: u64,
    },
}

pub struct XenbusScheme {
    xs: Xenstore,
    handles: BTreeMap<usize, Handle>,
    next: usize,
    changed: Vec<usize>,
}

fn err(e: XsError) -> Error {
    match e {
        XsError::Server(s) if s == "ENOENT" => Error::new(ENOENT),
        XsError::Server(s) if s == "EACCES" => Error::new(EACCES),
        XsError::Server(s) if s == "EINVAL" => Error::new(EINVAL),
        XsError::Timeout => Error::new(ETIMEDOUT),
        _ => Error::new(EIO),
    }
}

impl XenbusScheme {
    pub fn new(xs: Xenstore) -> Self {
        Self {
            xs,
            handles: BTreeMap::new(),
            next: SCHEME_ROOT_ID + 1,
            changed: Vec::new(),
        }
    }

    /// Hand pending watch events to their watch handles, and note which
    /// handles changed (take_changed), so the main loop can send them an event.
    fn deliver(&mut self) {
        self.xs.pump();
        for (_path, token) in std::mem::take(&mut self.xs.events) {
            if let Some(id) = token
                .strip_prefix("redox-xenbus-")
                .and_then(|t| t.parse::<usize>().ok())
            {
                if let Some(Handle::Watch { count, .. }) = self.handles.get_mut(&id) {
                    *count += 1;
                    if !self.changed.contains(&id) {
                        self.changed.push(id);
                    }
                }
            }
        }
    }

    /// Watch handles that fired since the last call (collects new events first).
    pub fn take_changed(&mut self) -> Vec<usize> {
        self.deliver();
        std::mem::take(&mut self.changed)
    }

    /// The xenstore event channel's file descriptor (see Xenstore::evtchn_fd).
    pub fn evtchn_fd(&self) -> usize {
        self.xs.evtchn_fd()
    }
}

impl SchemeSync for XenbusScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(SCHEME_ROOT_ID)
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if dirfd != SCHEME_ROOT_ID {
            return Err(Error::new(EACCES));
        }
        if ctx.uid != 0 {
            return Err(Error::new(EPERM));
        }
        let path = path.trim_start_matches('/');
        let (kind, xpath) = path.split_once('/').ok_or(Error::new(ENOENT))?;
        // "read//local/domain/0/name" keeps the absolute path after the kind.
        let xpath = xpath.to_string();
        let id = self.next;
        let handle = match kind {
            "read" => Handle::Data(self.xs.read(&xpath).map_err(err)?.into_bytes()),
            "list" => {
                let mut s = self.xs.directory(&xpath).map_err(err)?.join("\n");
                s.push('\n');
                Handle::Data(s.into_bytes())
            }
            "write" => Handle::Write(xpath),
            "perms" => Handle::Perms(xpath),
            "clear" => {
                // Set the node to the empty string (a write of zero bytes would
                // never reach this scheme). Guests acknowledge control/shutdown so.
                self.xs.write(&xpath, b"").map_err(err)?;
                Handle::Data(Vec::new())
            }
            "rm" => {
                self.xs.rm(&xpath).map_err(err)?;
                Handle::Data(Vec::new())
            }
            "watch" => {
                let token = format!("redox-xenbus-{id}");
                self.xs.watch(&xpath, &token).map_err(err)?;
                Handle::Watch {
                    path: xpath,
                    token,
                    count: 0,
                }
            }
            _ => return Err(Error::new(ENOENT)),
        };
        self.next += 1;
        self.handles.insert(id, handle);
        self.deliver();
        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        if matches!(self.handles.get(&id), Some(Handle::Watch { .. })) {
            self.deliver();
        }
        match self.handles.get(&id).ok_or(Error::new(EBADF))? {
            Handle::Data(d) => {
                let start = (offset as usize).min(d.len());
                let n = buf.len().min(d.len() - start);
                buf[..n].copy_from_slice(&d[start..start + n]);
                Ok(n)
            }
            Handle::Watch { count, .. } => {
                let b = count.to_ne_bytes();
                let n = buf.len().min(8);
                buf[..n].copy_from_slice(&b[..n]);
                Ok(n)
            }
            Handle::Write(_) | Handle::Perms(_) => Err(Error::new(EBADF)),
        }
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        match self.handles.get(&id).ok_or(Error::new(EBADF))? {
            Handle::Write(p) => {
                let p = p.clone();
                self.xs.write(&p, buf).map_err(err)?;
            }
            Handle::Perms(p) => {
                let p = p.clone();
                let s = String::from_utf8_lossy(buf).to_string();
                let perms: Vec<&str> = s.split_whitespace().collect();
                self.xs.set_perms(&p, &perms).map_err(err)?;
            }
            _ => return Err(Error::new(EBADF)),
        }
        self.deliver();
        Ok(buf.len())
    }

    fn fevent(
        &mut self,
        id: usize,
        _flags: syscall::EventFlags,
        _ctx: &CallerCtx,
    ) -> Result<syscall::EventFlags> {
        // Events come from the main loop when a watch fires (post_fevent).
        self.handles.get(&id).ok_or(Error::new(EBADF))?;
        Ok(syscall::EventFlags::empty())
    }

    fn fpath(&mut self, _id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        FpathWriter::with(buf, "xenbus", |_| Ok(()))
    }

    fn fstat(&mut self, id: usize, stat: &mut syscall::Stat, _ctx: &CallerCtx) -> Result<()> {
        let size = match self.handles.get(&id) {
            Some(Handle::Data(d)) => d.len() as u64,
            Some(Handle::Watch { .. }) => 8,
            _ => 0,
        };
        stat.st_mode = 0o600 | MODE_CHR;
        stat.st_size = size;
        stat.st_nlink = 1;
        Ok(())
    }

    fn on_close(&mut self, id: usize) {
        if let Some(Handle::Watch { path, token, .. }) = self.handles.remove(&id) {
            let _ = self.xs.unwatch(&path, &token);
        }
    }
}
