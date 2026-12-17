//! The Qubes file copy stream (qubes-linux-utils qrexec-lib, pack.c / unpack.c).
//!
//! Sender to receiver, for each file: a header
//!   namelen u32 (including the NUL), mode u32, filelen u64,
//!   atime u32, atime_nsec u32, mtime u32, mtime_nsec u32   (32 bytes, little endian)
//! then the name (relative path, NUL-terminated), then `filelen` bytes: the
//! file's data, or a symlink's target; directories have none and are sent
//! before and again after their contents. A header with namelen 0 ends it.
//! Receiver to sender at the end: error_code u32, pad u32, crc32 u64, then
//! last_namelen u32 and that many bytes of the last name. The CRC-32 (IEEE,
//! zlib's) covers every byte the sender sent, end marker included.
pub const HDR: usize = 32;
pub const S_IFMT: u32 = 0o170000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFLNK: u32 = 0o120000;
pub const MAX_PATH_LENGTH: usize = 16384;

// Linux errno values: the other end is usually a Linux qube.
pub const EEXIST: u32 = 17;
pub const EINVAL: u32 = 22;
pub const EIO: u32 = 5;
pub const EILSEQ: u32 = 84;
pub const EREMOTEIO: u32 = 121;

pub struct Header {
    pub namelen: u32,
    pub mode: u32,
    pub filelen: u64,
    pub atime: u32,
    pub atime_nsec: u32,
    pub mtime: u32,
    pub mtime_nsec: u32,
}

impl Header {
    pub fn to_bytes(&self) -> [u8; HDR] {
        let mut b = [0u8; HDR];
        b[0..4].copy_from_slice(&self.namelen.to_le_bytes());
        b[4..8].copy_from_slice(&self.mode.to_le_bytes());
        b[8..16].copy_from_slice(&self.filelen.to_le_bytes());
        b[16..20].copy_from_slice(&self.atime.to_le_bytes());
        b[20..24].copy_from_slice(&self.atime_nsec.to_le_bytes());
        b[24..28].copy_from_slice(&self.mtime.to_le_bytes());
        b[28..32].copy_from_slice(&self.mtime_nsec.to_le_bytes());
        b
    }
    pub fn from_bytes(b: &[u8; HDR]) -> Self {
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        Header {
            namelen: u(0),
            mode: u(4),
            filelen: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            atime: u(16),
            atime_nsec: u(20),
            mtime: u(24),
            mtime_nsec: u(28),
        }
    }
}

/// CRC-32 as Qubes's Crc32_ComputeBuf (reflected 0xEDB88320, pre/post inverted).
pub struct Crc(u32);

impl Crc {
    pub fn new() -> Self {
        Crc(0)
    }
    pub fn update(&mut self, data: &[u8]) {
        let mut c = !self.0;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
        }
        self.0 = !c;
    }
    pub fn value(&self) -> u32 {
        self.0
    }
}

impl Default for Crc {
    fn default() -> Self {
        Self::new()
    }
}

pub fn result_bytes(code: u32, crc: u32, last: &str) -> Vec<u8> {
    let mut v = code.to_le_bytes().to_vec();
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&(crc as u64).to_le_bytes());
    v.extend_from_slice(&(last.len() as u32).to_le_bytes());
    v.extend_from_slice(last.as_bytes());
    v
}

pub fn errno_text(code: u32) -> &'static str {
    match code {
        0 => "ok",
        EEXIST => "a file with that name already exists in QubesIncoming",
        EINVAL => "corrupted data or a name the receiver refused",
        EILSEQ => "forbidden character in a file name",
        122 => "receiver's size or file limit exceeded (EDQUOT)",
        EREMOTEIO => "the stream ended without its end marker",
        EIO => "I/O error",
        _ => "error",
    }
}
