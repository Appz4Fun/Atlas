//! Inner file names from RAR4 and RAR5 headers, in one article's bytes.
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use super::facts::{self, Twin};
use super::{Encryption, FileFacts, Listing, MAX_NAME_BYTES, PasswordTest, crc32};

const MAX_BLOCKS: usize = 65_536;
const MARK4: &[u8] = b"Rar!\x1a\x07\x00";
const MARK5: &[u8] = b"Rar!\x1a\x07\x01\x00";

/// By its marker. No marker: damaged.
pub fn list(data: &[u8]) -> Listing {
    list_with_password(data, None)
}

/// By its marker, decrypting `-hp` encrypted headers when `password` is given and matches.
pub fn list_with_password(data: &[u8], password: Option<&str>) -> Listing {
    if data.starts_with(MARK5) {
        list5_with_password(data, password)
    } else if data.starts_with(MARK4) {
        list4_with_password(data, password)
    } else {
        Listing { damaged: true, ..Default::default() }
    }
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

pub fn list4(data: &[u8]) -> Listing {
    list4_with_password(data, None)
}

pub fn list4_with_password(data: &[u8], password: Option<&str>) -> Listing {
    let mut l = Listing::default();
    let mut pos = 7usize;
    let mut encrypted_headers = false;
    let mut salt_cache = Rar4KeyCache::default();
    let mut main_flags = 0u16;
    for _ in 0..MAX_BLOCKS {
        if encrypted_headers {
            let Some(pw) = password else { return l };
            let Some((hdr_bytes, header, _)) = decrypt_rar4_header(data, pos, pw, &mut salt_cache) else {
                return l;
            };
            let (Some(ty), Some(flags)) = (header.get(2).copied(), le16(&header, 3)) else { return l };
            if ty == 0x7b {
                l.complete = true;
                return l;
            }
            let mut add = 0u64;
            if flags & 0x8000 != 0 {
                let Some(low) = le32(&header, 7) else { return l };
                add = u64::from(low);
            }
            if ty == 0x74 {
                let Some(high_pack) = file4(&mut l, &header, flags, main_flags) else { return l };
                add |= high_pack << 32;
                if l.files.len() >= super::MAX_ENTRIES {
                    return l;
                }
            } else if ty == 0x7a {
                owner4(&mut l, &header, flags);
            }
            let next = (pos as u64).saturating_add(hdr_bytes as u64).saturating_add(add);
            match usize::try_from(next).ok().filter(|n| *n <= data.len()) {
                Some(n) => pos = n,
                None => return l,
            }
            continue;
        }
        // what isnt there yet is truncation, not damage
        let Some(start) = data.get(pos..).filter(|rest| rest.len() >= 7) else { return l };
        let (Some(ty), Some(flags), Some(size)) = (start.get(2).copied(), le16(start, 3), le16(start, 5)) else {
            return l;
        };
        let size = usize::from(size);
        let Some(header) = start.get(..size) else { return l };
        if size < 7 {
            l.damaged = true;
            return l;
        }
        if matches!(ty, 0x73 | 0x74 | 0x7a) {
            // an old main header with a comment inside has only its first 13 bytes covered
            let covered = if ty == 0x73 && flags & 0x0002 != 0 { header.get(2..13) } else { header.get(2..) };
            let stored = le16(header, 0);
            if covered.is_none_or(|c| Some(crc32(c) as u16) != stored) {
                l.damaged = true;
                return l;
            }
        }
        if ty == 0x73 {
            main_flags = flags;
        }
        if ty == 0x73 && flags & 0x0080 != 0 {
            // what follows is salt and AES data
            l.encrypted = true;
            l.encryption = Some(Encryption::Rar4Aes128);
            l.headers_encrypted = true;
            // the salt before the next block: the archive's own, and all an outsider sees of it
            if let Some(salt) = pos.checked_add(size).and_then(|at| data.get(at..at.checked_add(8)?)) {
                l.twin = Some(Twin::new("rar4hp", salt));
            }
            let Some(pw) = password.filter(|pw| !pw.is_empty()) else { return l };
            let _ = pw;
            let Some(next) = pos.checked_add(size).filter(|n| *n <= data.len()) else { return l };
            pos = next;
            encrypted_headers = true;
            continue;
        }
        if ty == 0x7b {
            l.complete = true;
            return l;
        }
        let mut add = 0u64;
        if flags & 0x8000 != 0 {
            let Some(low) = le32(header, 7) else {
                l.damaged = true;
                return l;
            };
            add = u64::from(low);
        }
        if ty == 0x74 {
            let Some(high_pack) = file4(&mut l, header, flags, main_flags) else { return l };
            add |= high_pack << 32;
            if l.files.len() >= super::MAX_ENTRIES {
                return l;
            }
        } else if ty == 0x7a {
            owner4(&mut l, header, flags);
        }
        let next = (pos as u64).saturating_add(size as u64).saturating_add(add);
        match usize::try_from(next).ok().filter(|n| *n <= data.len()) {
            Some(n) => pos = n,
            // inside one article this is the normal end
            None => return l,
        }
    }
    l
}

/// A file block's name and size, and the high half of its packed size. None: damaged.
fn file4(l: &mut Listing, header: &[u8], flags: u16, main_flags: u16) -> Option<u64> {
    let fields = || -> Option<(u32, u32, u32, &[u8])> {
        let (unp, name_len) = (le32(header, 11)?, usize::from(le16(header, 26)?));
        let (high_pack, high_unp, name_at): (u32, u32, usize) =
            if flags & 0x0100 != 0 { (le32(header, 32)?, le32(header, 36)?, 40) } else { (0, 0, 32) };
        if header.len() < 32 {
            return None;
        }
        Some((unp, high_pack, high_unp, header.get(name_at..name_at.checked_add(name_len)?)?))
    };
    let Some((unp, high_pack, high_unp, name)) = fields() else {
        l.damaged = true;
        return None;
    };
    if flags & 0x0004 != 0 {
        l.encrypted = true;
        l.encryption = Some(Encryption::Rar4Aes128);
    }
    let name_end = (if flags & 0x0100 != 0 { 40usize } else { 32 }).saturating_add(name.len());
    // -p: a salt per file after the name, the archive's own
    if flags & 0x0400 != 0
        && l.twin.is_none()
        && let Some(salt) = header.get(name_end..name_end + 8)
    {
        l.twin = Some(Twin::new("rar4", salt));
    }
    if flags & 0x00e0 != 0x00e0 {
        let size = u64::from(unp) | u64::from(high_unp) << 32;
        let host = header.get(15).copied();
        // a split file's CRC is its part's until the last volume
        let crc = (flags & 0x0002 == 0).then(|| le32(header, 16)).flatten();
        // the DOS time is the packer's own clock: never kept, only set against the post for the zone guess
        l.saw_local(le32(header, 20).and_then(facts::dos32_wall_secs));
        if l.packer.is_none() {
            l.packer = Some(packer4(header, flags, main_flags));
        }
        let facts = FileFacts { crc32: crc, mtime: None, host_os: host.map(facts::rar4_host) };
        l.push_with(&name4(name, flags), Some(size), facts);
    }
    Some(u64::from(high_pack))
}

/// How a RAR4 file was packed: the version needed to unpack it, its method and dictionary, the host, solid, and
/// whether it keeps extended times.
fn packer4(header: &[u8], flags: u16, main_flags: u16) -> String {
    let mut out = String::from("RAR4");
    if let Some(ver) = header.get(24) {
        out.push_str(&format!(" · unpack {}.{}", ver / 10, ver % 10));
    }
    if let Some(method) = header.get(25) {
        out.push_str(&format!(" · m{}", method.saturating_sub(0x30)));
    }
    out.push_str(&format!(" · dict {}", facts::dict_word(64 << 10 << ((flags & 0x00e0) >> 5))));
    if let Some(host) = header.get(15) {
        out.push_str(&format!(" · {}", facts::host_word(facts::rar4_host(*host))));
    }
    if main_flags & 0x0008 != 0 {
        out.push_str(" · solid");
    }
    if main_flags & 0x0040 != 0 {
        out.push_str(" · recovery record");
    }
    if flags & 0x1000 != 0 {
        out.push_str(" · extended times");
    }
    out
}

/// RAR 3.x's Unix owner subblock (`UOW`): the owner's and group's names after the block's name, split by a NUL.
fn owner4(l: &mut Listing, header: &[u8], flags: u16) {
    if l.owner.is_some() {
        return;
    }
    let name_at: usize = if flags & 0x0100 != 0 { 40 } else { 32 };
    let Some(len) = le16(header, 26).map(usize::from) else { return };
    if header.get(name_at..name_at + len) != Some(b"UOW".as_slice()) {
        return;
    }
    let Some(data) = header.get(name_at + len..) else { return };
    let Some(nul) = data.iter().position(|b| *b == 0) else { return };
    let (user, group) = (data.get(..nul).unwrap_or_default(), data.get(nul + 1..).unwrap_or_default());
    let group = group.split(|b| *b == 0).next().unwrap_or_default();
    let text = |b: &[u8]| (!b.is_empty()).then(|| String::from_utf8_lossy(b).into_owned());
    l.owner = facts::owner_text(text(user).as_deref(), text(group).as_deref(), None, None);
}

fn name4(raw: &[u8], flags: u16) -> String {
    if flags & 0x0200 != 0
        && let Some(nul) = raw.iter().position(|b| *b == 0)
        && let (Some(name), Some(enc)) = (raw.get(..nul), raw.get(nul + 1..))
    {
        return unicode4(name, enc);
    }
    String::from_utf8_lossy(raw).into_owned()
}

/// The packed unicode form: commands of 2 bits, high bits first, from flag bytes in the stream.
fn unicode4(name: &[u8], enc: &[u8]) -> String {
    let mut bytes = enc.iter().copied();
    let Some(high) = bytes.next() else { return String::from_utf8_lossy(name).into_owned() };
    let high = u16::from(high) << 8;
    let mut out: Vec<u16> = Vec::new();
    let (mut flags, mut bits) = (0u8, 0u32);
    while out.len() < MAX_NAME_BYTES {
        if bits == 0 {
            let Some(f) = bytes.next() else { break };
            flags = f;
            bits = 8;
        }
        let command = flags >> 6;
        flags = flags.wrapping_shl(2);
        bits -= 2;
        match command {
            0 => {
                let Some(b) = bytes.next() else { break };
                out.push(u16::from(b));
            }
            1 => {
                let Some(b) = bytes.next() else { break };
                out.push(u16::from(b) | high);
            }
            2 => {
                let (Some(a), Some(b)) = (bytes.next(), bytes.next()) else { break };
                out.push(u16::from_le_bytes([a, b]));
            }
            _ => {
                let Some(len) = bytes.next() else { break };
                let correction = if len & 0x80 != 0 {
                    let Some(k) = bytes.next() else { break };
                    Some(k)
                } else {
                    None
                };
                for _ in 0..usize::from(len & 0x7f) + 2 {
                    let Some(c) = name.get(out.len()).copied() else { break };
                    out.push(match correction {
                        Some(k) => u16::from(c.wrapping_add(k)) | high,
                        None => u16::from(c),
                    });
                }
            }
        }
    }
    String::from_utf16_lossy(&out)
}

/// little-endian base 128, 10 bytes at most, a 10th above 1 rejected
fn vint(b: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for i in 0..10u32 {
        let byte = *b.get(*pos)?;
        *pos += 1;
        if i == 9 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

pub fn list5_with_password(data: &[u8], password: Option<&str>) -> Listing {
    let mut l = Listing::default();
    let mut pos = 8usize;
    let mut hdr_key: Option<[u8; 32]> = None;
    let mut main = 0u64;
    for _ in 0..MAX_BLOCKS {
        if let Some(key) = &hdr_key {
            let (hdr_bytes, inner) = match decrypt_rar5_header(data, pos, key) {
                Ok(Some(v)) => v,
                Ok(None) => return l,
                Err(()) => {
                    if l.password_check.is_some() {
                        l.damaged = true;
                    }
                    return l;
                }
            };
            let Some(block) = block5(&mut l, &inner, password, &mut hdr_key, &mut main) else {
                l.damaged = true;
                return l;
            };
            if l.complete || l.files.len() >= super::MAX_ENTRIES {
                return l;
            }
            let next = (pos as u64).saturating_add(hdr_bytes as u64).saturating_add(block);
            match usize::try_from(next).ok().filter(|n| *n <= data.len()) {
                Some(n) => pos = n,
                None => return l,
            }
            continue;
        }
        let Some(rest) = data.get(pos..).filter(|rest| rest.len() >= 4) else { return l };
        // the header's size: 3 bytes at most, and running out is truncation
        let (mut size, mut size_len) = (0usize, 0usize);
        loop {
            let Some(byte) = rest.get(4 + size_len).copied() else { return l };
            size |= usize::from(byte & 0x7f) << (7 * size_len);
            size_len += 1;
            if byte & 0x80 == 0 {
                break;
            }
            if size_len == 3 {
                l.damaged = true;
                return l;
            }
        }
        if size == 0 {
            l.damaged = true;
            return l;
        }
        let Some(body) = rest.get(4..4 + size_len + size) else { return l };
        if le32(rest, 0) != Some(crc32(body)) {
            l.damaged = true;
            return l;
        }
        let Some(inner) = body.get(size_len..) else { return l };
        let Some(block) = block5(&mut l, inner, password, &mut hdr_key, &mut main) else {
            l.damaged = true;
            return l;
        };
        if l.complete || (l.headers_encrypted && hdr_key.is_none()) || l.files.len() >= super::MAX_ENTRIES {
            return l;
        }
        let next = (pos as u64).saturating_add((4 + size_len + size) as u64).saturating_add(block);
        match usize::try_from(next).ok().filter(|n| *n <= data.len()) {
            Some(n) => pos = n,
            None => return l,
        }
    }
    l
}

/// One verified header: what it says goes in `l`, and its data size comes back.
/// None: a read failed inside a header whose CRC was right, soo it's damaged.
fn block5(
    l: &mut Listing,
    inner: &[u8],
    password: Option<&str>,
    hdr_key: &mut Option<[u8; 32]>,
    main: &mut u64,
) -> Option<u64> {
    let mut p = 0usize;
    let ty = vint(inner, &mut p)?;
    let flags = vint(inner, &mut p)?;
    let extra = if flags & 1 != 0 { usize::try_from(vint(inner, &mut p)?).ok()? } else { 0 };
    let data = if flags & 2 != 0 { vint(inner, &mut p)? } else { 0 };
    let end = inner.len().checked_sub(extra)?;
    if end < p {
        return None;
    }
    match ty {
        1 => {
            // the main header's flags: volume, volume number, solid, recovery record, locked
            *main = vint(inner, &mut p)?;
        }
        4 => {
            l.encrypted = true;
            l.encryption = Some(Encryption::Rar5Aes256);
            l.headers_encrypted = true;
            let body = inner.get(p..end)?;
            // the header's own: version, flags, kdf, salt, check
            let check = password_check(body, false);
            l.password_check = check.map(PasswordTest::Rar5).or(l.password_check);
            // salt and check: the same in every volume of the archive, and in no other archive
            if let Some((_, salt, _)) = crypt_kdf_salt_iv(body, false) {
                let mut bytes = salt.to_vec();
                if let Some(c) = check {
                    bytes.extend(c.check);
                }
                l.twin = Some(Twin::new("rar5hp", &bytes));
            }
            if hdr_key.is_none()
                && let Some(pw) = password.filter(|pw| !pw.is_empty())
                && let Some((kdf, salt, _)) = crypt_kdf_salt_iv(body, false)
            {
                *hdr_key = derive_rar5_key(pw, kdf, &salt, check);
            }
        }
        5 => l.complete = true,
        2 | 3 => {
            let file_flags = vint(inner, &mut p)?;
            let unpacked = vint(inner, &mut p)?;
            let _attributes = vint(inner, &mut p)?;
            let mut mtime = None;
            if file_flags & 2 != 0 {
                mtime = le32(inner, p).map(i64::from);
                p = p.checked_add(4)?;
            }
            let mut crc = None;
            if file_flags & 4 != 0 {
                crc = le32(inner, p);
                p = p.checked_add(4)?;
            }
            let compression = vint(inner, &mut p)?;
            let host = vint(inner, &mut p)?;
            let name_len = usize::try_from(vint(inner, &mut p)?).ok()?;
            let name_end = p.checked_add(name_len)?;
            if name_end > end {
                return None;
            }
            let name = inner.get(p..name_end)?;
            if ty == 2 {
                let area = inner.get(end..)?;
                if encrypted_record(area) {
                    l.encrypted = true;
                    l.encryption = Some(Encryption::Rar5Aes256);
                    l.password_check = l.password_check.or_else(|| record_check(area).map(PasswordTest::Rar5));
                    if l.twin.is_none()
                        && let Some((_, salt, iv, _)) = rar5_record_params(area)
                    {
                        l.twin = Some(Twin::new("rar5", &[salt, iv].concat()));
                    }
                }
                let extras = extras5(area);
                if l.owner.is_none() {
                    l.owner = extras.owner.clone();
                }
                if file_flags & 1 == 0 {
                    let size = (file_flags & 8 == 0).then_some(unpacked);
                    // a split file's CRC is its part's in every volume it goes on from (header flag 0x10, as unrar
                    // checks it against the packed part); the last volume's (0x08 alone) is the whole file's. In an
                    // encrypted archive it can be an HMAC of the key (the record's flag 2, which `-hp` headers
                    // don't always show), soo none is kept there
                    let crc = crc.filter(|_| flags & 0x10 == 0 && !l.encrypted && !hashmac_record(area));
                    if l.packer.is_none() {
                        l.packer = Some(packer5(compression, host, *main, file_flags, &extras));
                    }
                    let facts =
                        FileFacts { crc32: crc, mtime: extras.mtime.or(mtime), host_os: Some(facts::rar5_host(host)) };
                    l.push_with(&String::from_utf8_lossy(name), size, facts);
                }
            }
        }
        _ => {}
    }
    Some(data)
}

/// What a RAR5 file's extra area says about it: the HTIME record's mtime and how it keeps times, and the Unix
/// owner record.
#[derive(Default)]
struct Extras5 {
    mtime: Option<i64>,
    /// `filetime`, `unix`, `unix-ns`: how HTIME keeps times, which tells the packing OS
    times: Option<&'static str>,
    owner: Option<facts::Private>,
}

fn extras5(area: &[u8]) -> Extras5 {
    let mut out = Extras5::default();
    let mut p = 0usize;
    while p < area.len() {
        let Some(size) = vint(area, &mut p).and_then(|s| usize::try_from(s).ok()).filter(|s| *s > 0) else {
            return out;
        };
        let Some(end) = p.checked_add(size).filter(|e| *e <= area.len()) else { return out };
        let mut at = p;
        match vint(area, &mut at) {
            Some(3) => htime5(area.get(at..end).unwrap_or_default(), &mut out),
            Some(6) => out.owner = owner5(area.get(at..end).unwrap_or_default()),
            _ => {}
        }
        p = end;
    }
    out
}

/// HTIME: flags (1 Unix time, else FILETIME; 2 mtime, 4 ctime, 8 atime; 0x10 Unix nanoseconds), then the times.
fn htime5(b: &[u8], out: &mut Extras5) {
    let mut p = 0usize;
    let Some(flags) = vint(b, &mut p) else { return };
    let unix = flags & 1 != 0;
    out.times = Some(match (unix, flags & 0x10 != 0) {
        (false, _) => "filetime",
        (true, false) => "unix",
        (true, true) => "unix-ns",
    });
    if flags & 2 == 0 {
        return;
    }
    out.mtime = if unix {
        le32(b, p).map(i64::from)
    } else {
        b.get(p..p + 8).and_then(|t| t.try_into().ok()).map(u64::from_le_bytes).and_then(facts::filetime_secs)
    };
}

/// The Unix owner record: flags (1 user name, 2 group name, 4 uid, 8 gid), names as a length and bytes, ids as
/// numbers.
fn owner5(b: &[u8]) -> Option<facts::Private> {
    let mut p = 0usize;
    let flags = vint(b, &mut p)?;
    let name = |on: bool, p: &mut usize| -> Option<Option<String>> {
        if !on {
            return Some(None);
        }
        let len = usize::try_from(vint(b, p)?).ok()?;
        let bytes = b.get(*p..p.checked_add(len)?)?;
        *p += len;
        Some(Some(String::from_utf8_lossy(bytes).into_owned()))
    };
    let user = name(flags & 1 != 0, &mut p)?;
    let group = name(flags & 2 != 0, &mut p)?;
    let uid = if flags & 4 != 0 { Some(vint(b, &mut p)?) } else { None };
    let gid = if flags & 8 != 0 { Some(vint(b, &mut p)?) } else { None };
    facts::owner_text(user.as_deref(), group.as_deref(), uid, gid)
}

/// How a RAR5 file was packed: its compression version (0 RAR 5, 1 RAR 7), method, dictionary, host, solid and
/// recovery record from the main header, and how its times are kept.
fn packer5(compression: u64, host: u64, main: u64, file_flags: u64, extras: &Extras5) -> String {
    let version = compression & 0x3f;
    let method = (compression >> 7) & 7;
    let dict = 128u64 << 10 << ((compression >> 10) & 0x1f);
    let mut out = format!(
        "RAR5 · v{version} · m{method} · dict {} · {}",
        facts::dict_word(dict),
        facts::host_word(facts::rar5_host(host))
    );
    if compression & 0x40 != 0 || main & 4 != 0 {
        out.push_str(" · solid");
    }
    if main & 8 != 0 {
        out.push_str(" · recovery record");
    }
    if main & 0x10 != 0 {
        out.push_str(" · locked");
    }
    match (extras.times, file_flags & 2 != 0) {
        (Some(t), _) => out.push_str(&format!(" · times {t}")),
        (None, true) => out.push_str(" · times header"),
        (None, false) => out.push_str(" · no times"),
    }
    out
}

/// What RAR5 keeps to test a password: `2^kdf` rounds over `salt` have to fold down to `check`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasswordCheck {
    pub kdf: u8,
    pub salt: [u8; 16],
    pub check: [u8; 8],
}

pub type Rar5PswCheck = PasswordCheck;

/// More rounds than this take too long to run while a page waits. Capped at 2^16 (65,536 rounds) to prevent DoS.
pub const MAX_KDF: u8 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EncryptionMode {
    None,
    HeaderEncryptedHp,
    CandidateHp,
    IndeterminateIncomplete,
    Indeterminate,
}

impl EncryptionMode {
    pub fn is_encrypted(self) -> bool {
        matches!(self, EncryptionMode::HeaderEncryptedHp | EncryptionMode::CandidateHp)
    }

    pub fn is_candidate(self) -> bool {
        matches!(self, EncryptionMode::HeaderEncryptedHp | EncryptionMode::CandidateHp)
    }
}

pub struct Rar5Header;

impl Rar5Header {
    /// Zero-download RAR5 -hp archive encryption detection candidate heuristic from NZB/overview volume sizes.
    pub fn detect_encryption(volume_sizes: &[i64]) -> EncryptionMode {
        let valid: Vec<i64> = volume_sizes.iter().copied().filter(|&s| s > 0).collect();
        if valid.is_empty() {
            return EncryptionMode::None;
        }
        if valid.len() == 1 {
            let s = match valid.first() {
                Some(v) => *v,
                None => return EncryptionMode::None,
            };
            let rem = s.rem_euclid(16);
            if rem == 14 || rem == 10 {
                return EncryptionMode::CandidateHp;
            }
            return EncryptionMode::None;
        }

        let n = valid.len();
        let nominal = match valid.first() {
            Some(v) => *v,
            None => return EncryptionMode::None,
        };
        let nominal_slice = match valid.get(..n.saturating_sub(1)) {
            Some(slice) => slice,
            None => return EncryptionMode::None,
        };
        let nominal_match = nominal_slice.iter().all(|&v| v == nominal);
        let tail = match valid.get(n.saturating_sub(1)) {
            Some(v) => *v,
            None => return EncryptionMode::None,
        };

        if !nominal_match {
            return EncryptionMode::Indeterminate;
        }

        if tail == nominal {
            return EncryptionMode::IndeterminateIncomplete;
        }

        let rem = tail.rem_euclid(16);
        if rem == 14 || rem == 10 { EncryptionMode::HeaderEncryptedHp } else { EncryptionMode::None }
    }

    /// Article 1 Block Type 4 inspection:
    /// Inspects article 1 prefix for RAR5 magic and checks if the following block header type is 4 (Encryption Header).
    pub fn verify_article1(bytes: &[u8]) -> bool {
        if !bytes.starts_with(MARK5) {
            return false;
        }
        let pos = MARK5.len();
        let Some(rest) = bytes.get(pos..) else { return false };
        if rest.len() < 4 {
            return false;
        }
        let mut size_len = 0usize;
        let mut size = 0usize;
        loop {
            let Some(byte) = rest.get(4 + size_len).copied() else { return false };
            size |= usize::from(byte & 0x7f) << (7 * size_len);
            size_len += 1;
            if byte & 0x80 == 0 {
                break;
            }
            if size_len == 3 {
                return false;
            }
        }
        if size == 0 {
            return false;
        }
        let Some(end) = (4 + size_len).checked_add(size) else { return false };
        let Some(body) = rest.get(4..end) else { return false };
        if le32(rest, 0) != Some(crc32(body)) {
            return false;
        }
        let Some(inner) = body.get(size_len..) else { return false };
        let mut p = 0usize;
        let Some(ty) = vint(inner, &mut p) else { return false };
        ty == 4
    }

    pub fn inspect_article1_block4(bytes: &[u8]) -> bool {
        Self::verify_article1(bytes)
    }
}

impl PasswordCheck {
    pub fn new(kdf: u8, salt: [u8; 16], check: [u8; 8]) -> Self {
        PasswordCheck { kdf, salt, check }
    }

    pub fn verify(&self, candidate: &str) -> bool {
        self.accepts(candidate).unwrap_or(false)
    }

    pub async fn verify_async(&self, candidate: &str) -> bool {
        let check = *self;
        let cand = candidate.to_string();
        tokio::task::spawn_blocking(move || check.verify(&cand)).await.unwrap_or(false)
    }

    /// Stored as kdf, salt, check.
    pub fn to_bytes(self) -> Vec<u8> {
        let mut out = vec![self.kdf];
        out.extend(self.salt);
        out.extend(self.check);
        out
    }

    pub fn from_bytes(b: &[u8]) -> Option<PasswordCheck> {
        if b.len() < 25 {
            return None;
        }
        Some(PasswordCheck {
            kdf: *b.first()?,
            salt: b.get(1..17)?.try_into().ok()?,
            check: b.get(17..25)?.try_into().ok()?,
        })
    }

    /// Whether this is the password. None: too many rounds to find out here.
    pub fn accepts(&self, password: &str) -> Option<bool> {
        if self.kdf > MAX_KDF {
            return None;
        }
        let hash = pbkdf2_sha256(password.as_bytes(), &self.salt, (1u32 << self.kdf) + 32)?;
        let mut folded = [0u8; 8];
        for (i, b) in hash.iter().enumerate() {
            if let Some(slot) = folded.get_mut(i % 8) {
                *slot ^= b;
            }
        }
        Some(folded == self.check)
    }
}

/// PBKDF2's first block, which is all RAR asks of it.
fn pbkdf2_sha256(password: &[u8], salt: &[u8], rounds: u32) -> Option<[u8; 32]> {
    use hmac::{Hmac, Mac};
    let keyed = Hmac::<sha2::Sha256>::new_from_slice(password).ok()?;
    let mut mac = keyed.clone();
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u: [u8; 32] = mac.finalize().into_bytes().into();
    let mut out = u;
    for _ in 1..rounds {
        let mut mac = keyed.clone();
        mac.update(&u);
        u = mac.finalize().into_bytes().into();
        for (o, b) in out.iter_mut().zip(u) {
            *o ^= b;
        }
    }
    Some(out)
}

/// `version, flags, kdf, salt, [iv,] check`. A check is only there with flag 1, and its sum has to be right.
pub fn password_check(body: &[u8], has_iv: bool) -> Option<PasswordCheck> {
    use sha2::Digest;
    let mut p = 0usize;
    let _version = vint(body, &mut p)?;
    let flags = vint(body, &mut p)?;
    if flags & 1 == 0 {
        return None;
    }
    let kdf = *body.get(p)?;
    p += 1;
    let salt: [u8; 16] = body.get(p..p + 16)?.try_into().ok()?;
    p += if has_iv { 32 } else { 16 };
    let check: [u8; 8] = body.get(p..p + 8)?.try_into().ok()?;
    let sum = body.get(p + 8..p + 12)?;
    (sha2::Sha256::digest(check).get(..4) == Some(sum)).then_some(PasswordCheck { kdf, salt, check })
}

/// The check in a file's encryption record.
fn record_check(area: &[u8]) -> Option<PasswordCheck> {
    let mut p = 0usize;
    while p < area.len() {
        let size = usize::try_from(vint(area, &mut p)?).ok().filter(|s| *s > 0)?;
        let end = p.checked_add(size).filter(|e| *e <= area.len())?;
        let mut at = p;
        if vint(area, &mut at) == Some(1) {
            return password_check(area.get(at..end)?, true);
        }
        p = end;
    }
    None
}

/// Whether a file's encryption record says its CRC32 and hash are HMACs of the key (flag 2): not the file's own.
fn hashmac_record(area: &[u8]) -> bool {
    let mut p = 0usize;
    while p < area.len() {
        let Some(size) = vint(area, &mut p).and_then(|s| usize::try_from(s).ok()).filter(|s| *s > 0) else {
            return false;
        };
        let Some(end) = p.checked_add(size).filter(|e| *e <= area.len()) else { return false };
        let mut at = p;
        if vint(area, &mut at) == Some(1) {
            let _version = vint(area, &mut at);
            return vint(area, &mut at).is_none_or(|flags| flags & 2 != 0);
        }
        p = end;
    }
    false
}

/// an extra area holding a file encryption record. A record of size 0 or past the area ends the walk
fn encrypted_record(area: &[u8]) -> bool {
    let mut p = 0usize;
    while p < area.len() {
        let Some(size) = vint(area, &mut p).and_then(|s| usize::try_from(s).ok()).filter(|s| *s > 0) else {
            return false;
        };
        let Some(end) = p.checked_add(size).filter(|e| *e <= area.len()) else { return false };
        let mut at = p;
        if vint(area, &mut at) == Some(1) {
            return true;
        }
        p = end;
    }
    false
}

/// Parses `(kdf, salt, iv)` from a RAR5 encryption header (`has_iv = false`) or file crypt record (`has_iv = true`).
pub fn crypt_kdf_salt_iv(body: &[u8], has_iv: bool) -> Option<(u8, [u8; 16], Option<[u8; 16]>)> {
    let mut p = 0usize;
    let version = vint(body, &mut p)?;
    if version != 0 {
        return None;
    }
    let _flags = vint(body, &mut p)?;
    let kdf = *body.get(p)?;
    p += 1;
    let salt: [u8; 16] = body.get(p..p + 16)?.try_into().ok()?;
    p += 16;
    let iv = if has_iv { Some(body.get(p..p + 16)?.try_into().ok()?) } else { None };
    Some((kdf, salt, iv))
}

/// `(kdf, salt, iv, check)` from a RAR5 file block's encryption record.
pub type Rar5CryptParams = (u8, [u8; 16], [u8; 16], Option<PasswordCheck>);

/// Extracts `(kdf, salt, iv, check)` from a RAR5 file block's extra area (record type 1).
pub fn rar5_record_params(area: &[u8]) -> Option<Rar5CryptParams> {
    let mut p = 0usize;
    while p < area.len() {
        let size = usize::try_from(vint(area, &mut p)?).ok().filter(|s| *s > 0)?;
        let end = p.checked_add(size).filter(|e| *e <= area.len())?;
        let mut at = p;
        if vint(area, &mut at) == Some(1) {
            let body = area.get(at..end)?;
            let (kdf, salt, Some(iv)) = crypt_kdf_salt_iv(body, true)? else { return None };
            let check = password_check(body, true);
            return Some((kdf, salt, iv, check));
        }
        p = end;
    }
    None
}

/// Derives RAR5's 32-byte AES-256 key, verifying `check` in the same PBKDF2 pass when present.
pub fn derive_rar5_key(password: &str, kdf: u8, salt: &[u8; 16], check: Option<PasswordCheck>) -> Option<[u8; 32]> {
    if kdf > MAX_KDF {
        return None;
    }
    let chk = check.map(|c| (c.check, sha256_first4(&c.check)));
    zipfast::crypto::derive_rar5_key(password, kdf, salt, chk)
}

fn sha256_first4(data: &[u8]) -> [u8; 4] {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(data);
    let mut out = [0u8; 4];
    if let Some(s) = d.get(..4) {
        out.copy_from_slice(s);
    }
    out
}

/// Decrypts one RAR5 `-hp` encrypted block header at `pos` (where the 16-byte IV sits).
/// Returns `Ok(Some((16 + enc_hdr_len, inner_header_bytes)))`, `Ok(None)` on truncation, or `Err(())` on CRC/format failure.
#[allow(clippy::result_unit_err)]
pub fn decrypt_rar5_header(data: &[u8], pos: usize, key: &[u8; 32]) -> Result<Option<(usize, Vec<u8>)>, ()> {
    let Some(first_end) = pos.checked_add(32) else { return Ok(None) };
    let (Some(iv_slice), Some(first_ct)) = (data.get(pos..pos + 16), data.get(pos + 16..first_end)) else {
        return Ok(None);
    };
    let Ok(iv): Result<[u8; 16], _> = iv_slice.try_into() else { return Ok(None) };
    let aes = super::aes::Aes::new(key).ok_or(())?;
    let mut previous: [u8; 16] = first_ct.try_into().map_err(|_| ())?;
    let mut first_dec = previous;
    aes.decrypt_block(&mut first_dec);
    for (byte, iv_byte) in first_dec.iter_mut().zip(iv) {
        *byte ^= iv_byte;
    }
    let (mut size, mut size_len) = (0usize, 0usize);
    loop {
        let Some(byte) = first_dec.get(4 + size_len).copied() else { return Err(()) };
        size |= usize::from(byte & 0x7f) << (7 * size_len);
        size_len += 1;
        if byte & 0x80 == 0 {
            break;
        }
        if size_len == 3 {
            return Err(());
        }
    }
    if size == 0 {
        return Err(());
    }
    let Some(raw_len) = (4 + size_len).checked_add(size) else { return Err(()) };
    let Some(enc_len) = raw_len.checked_add(15).map(|n| n & !15) else { return Err(()) };
    let Some(total_hdr) = 16usize.checked_add(enc_len) else { return Err(()) };
    let Some(hdr_end) = pos.checked_add(total_hdr) else { return Ok(None) };
    let Some(enc_hdr) = data.get(pos + 16..hdr_end) else { return Ok(None) };
    // The first block already supplied the bounded length. Reuse its plaintext and key schedule;
    // only the remaining complete blocks need decryption into the owned header buffer.
    let mut dec = enc_hdr.to_vec();
    dec.get_mut(..16).ok_or(())?.copy_from_slice(&first_dec);
    aes.decrypt_cbc_in_place(&mut previous, dec.get_mut(16..).ok_or(())?);
    let Some(body) = dec.get(4..raw_len) else { return Err(()) };
    if le32(&dec, 0) != Some(zipfast::crc32::hash(body)) {
        return Err(());
    }
    let Some(inner) = body.get(size_len..) else { return Err(()) };
    Ok(Some((total_hdr, inner.to_vec())))
}

const MAX_RAR5_KDF_DERIVATIONS: usize = 8;

/// Ciphertext read window needed to seek-decrypt a byte range within an encrypted RAR5 member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rar5CipherWindow {
    /// Absolute byte offset in the volume where the required ciphertext slice starts.
    pub volume_offset: u64,
    /// Number of ciphertext bytes to read (always a multiple of 16; 0 when `plain_len == 0`).
    pub cipher_len: usize,
    /// Byte offset (`0..16`) inside the decrypted plaintext blocks where the requested slice begins.
    pub trim_start: usize,
    /// Requested plaintext byte count.
    pub plain_len: usize,
    /// `true` when the first 16 bytes of the read window are the preceding ciphertext block (`C_{i-1}`).
    pub includes_prev_block: bool,
}

/// Layout and per-file encryption parameters for one RAR5 member in a volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rar5Member {
    /// Normalized member path/name within the archive.
    pub name: String,
    /// Absolute offset in the volume where this member's packed/ciphertext data begins.
    pub data_start: u64,
    /// Packed/ciphertext byte length in this volume.
    pub packed_len: u64,
    /// Unpacked file length when known (`file_flags & 8 == 0`).
    pub unpacked_len: Option<u64>,
    /// RAR5 compression method (`0` = stored).
    pub method: u8,
    /// Block header flag `0x08`: data continues from the previous volume.
    pub split_before: bool,
    /// Block header flag `0x10`: data continues in the next volume.
    pub split_after: bool,
    /// Per-file 16-byte AES-CBC IV from extra record type 1, or `None` when unencrypted.
    pub iv: Option<[u8; 16]>,
    /// PBKDF2 work-factor exponent from extra record type 1.
    pub kdf: Option<u8>,
    /// PBKDF2 16-byte salt from extra record type 1.
    pub salt: Option<[u8; 16]>,
    /// Optional RAR5 password verification check from extra record type 1.
    pub password_check: Option<PasswordCheck>,
}

impl Rar5Member {
    pub fn is_encrypted(&self) -> bool {
        self.iv.is_some()
    }

    pub fn is_stored(&self) -> bool {
        self.method == 0
    }

    /// Plaintext byte length readable from this single volume slice.
    pub fn readable_len(&self) -> u64 {
        if !self.split_before && !self.split_after && self.method == 0 {
            self.unpacked_len.map_or(self.packed_len, |u| u.min(self.packed_len))
        } else {
            self.packed_len
        }
    }

    /// Computes the aligned AES-CBC ciphertext window covering member-relative `offset..offset + len`.
    pub fn cipher_window(&self, offset: u64, len: usize) -> Option<Rar5CipherWindow> {
        self.iv?;
        if !self.packed_len.is_multiple_of(16) {
            return None;
        }
        let max_len = self.readable_len();
        if len == 0 {
            if offset > max_len {
                return None;
            }
            return Some(Rar5CipherWindow {
                volume_offset: self.data_start.checked_add(offset)?,
                cipher_len: 0,
                trim_start: 0,
                plain_len: 0,
                includes_prev_block: false,
            });
        }
        let end = offset.checked_add(len as u64)?;
        if end > max_len {
            return None;
        }
        let first_block = offset / 16;
        let end_block = end.div_ceil(16);
        if end_block.checked_mul(16)? > self.packed_len {
            return None;
        }
        let includes_prev_block = first_block > 0;
        let read_start_block = if includes_prev_block { first_block - 1 } else { 0 };
        let volume_offset = self.data_start.checked_add(read_start_block.checked_mul(16)?)?;
        let cipher_len = usize::try_from(end_block.checked_sub(read_start_block)?.checked_mul(16)?).ok()?;
        let trim_start = (offset % 16) as usize;
        Some(Rar5CipherWindow { volume_offset, cipher_len, trim_start, plain_len: len, includes_prev_block })
    }
}

#[derive(Clone)]
struct DerivedRar5Key {
    kdf: u8,
    salt: [u8; 16],
    check: Option<[u8; 8]>,
    key: [u8; 32],
}

/// Streaming-friendly RAR5 header layout and cached AES-256-CBC decryption state.
#[derive(Clone)]
pub struct Rar5Crypt {
    header_key: Option<[u8; 32]>,
    keys: Vec<DerivedRar5Key>,
    members: Vec<Rar5Member>,
    pub headers_encrypted: bool,
    pub password_check: Option<PasswordCheck>,
    pub complete: bool,
    pub damaged: bool,
}

impl std::fmt::Debug for Rar5Crypt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rar5Crypt")
            .field("header_key_present", &self.header_key.is_some())
            .field("derived_keys", &self.keys.len())
            .field("members", &self.members)
            .field("headers_encrypted", &self.headers_encrypted)
            .field("password_check", &self.password_check)
            .field("complete", &self.complete)
            .field("damaged", &self.damaged)
            .finish()
    }
}

struct FailedRar5Kdf {
    kdf: u8,
    salt: [u8; 16],
    check: Option<[u8; 8]>,
}

struct Rar5KdfCache {
    keys: Vec<DerivedRar5Key>,
    failed: Vec<FailedRar5Kdf>,
    attempts: usize,
}

impl Rar5KdfCache {
    fn new() -> Self {
        Self { keys: Vec::new(), failed: Vec::new(), attempts: 0 }
    }
}

fn derive_cached_key<F>(
    cache: &mut Rar5KdfCache,
    password: &str,
    kdf: u8,
    salt: [u8; 16],
    check: Option<PasswordCheck>,
    derive_fn: &mut F,
) -> Option<[u8; 32]>
where
    F: FnMut(&str, u8, &[u8; 16], Option<PasswordCheck>) -> Option<[u8; 32]>,
{
    let want_check = check.map(|c| c.check);
    if cache.failed.iter().any(|f| f.kdf == kdf && f.salt == salt && (want_check.is_none() || f.check == want_check)) {
        return None;
    }
    if let Some(existing) =
        cache.keys.iter().find(|e| e.kdf == kdf && e.salt == salt && (want_check.is_none() || e.check == want_check))
    {
        return Some(existing.key);
    }
    if cache.attempts >= MAX_RAR5_KDF_DERIVATIONS {
        return None;
    }
    cache.attempts += 1;
    let Some(key) = derive_fn(password, kdf, &salt, check) else {
        if !cache.failed.iter().any(|f| f.kdf == kdf && f.salt == salt && f.check == want_check) {
            cache.failed.push(FailedRar5Kdf { kdf, salt, check: want_check });
        }
        return None;
    };
    if let Some(chk) = want_check
        && let Some(existing) = cache.keys.iter_mut().find(|e| e.kdf == kdf && e.salt == salt && e.check.is_none())
    {
        existing.check = Some(chk);
        existing.key = key;
        return Some(key);
    }
    cache.keys.push(DerivedRar5Key { kdf, salt, check: want_check, key });
    Some(key)
}

impl Rar5Crypt {
    /// Parses RAR5 headers (including `-hp` encrypted headers when `password` matches), collecting member offsets,
    /// per-file IVs, and derived key material. Works on complete volumes or header-only volume prefixes.
    pub fn parse(data: &[u8], password: Option<&str>) -> Option<Self> {
        Self::parse_with_derive(data, password, derive_rar5_key)
    }

    fn parse_with_derive<F>(data: &[u8], password: Option<&str>, mut derive_fn: F) -> Option<Self>
    where
        F: FnMut(&str, u8, &[u8; 16], Option<PasswordCheck>) -> Option<[u8; 32]>,
    {
        if !data.starts_with(MARK5) {
            return None;
        }
        let mut out = Rar5Crypt {
            header_key: None,
            keys: Vec::new(),
            members: Vec::new(),
            headers_encrypted: false,
            password_check: None,
            complete: false,
            damaged: false,
        };
        let mut cache = Rar5KdfCache::new();
        let mut pos = MARK5.len();
        for _ in 0..MAX_BLOCKS {
            let (hdr_bytes, inner) = if let Some(key) = &out.header_key {
                match decrypt_rar5_header(data, pos, key) {
                    Ok(Some(v)) => v,
                    Ok(None) => break,
                    Err(()) => {
                        if out.password_check.is_some() {
                            out.damaged = true;
                        }
                        if out.members.is_empty() && out.password_check.is_none() {
                            out.header_key = None;
                            cache.keys.clear();
                        }
                        break;
                    }
                }
            } else {
                let Some(rest) = data.get(pos..).filter(|rest| rest.len() >= 4) else { break };
                let (mut size, mut size_len) = (0usize, 0usize);
                loop {
                    let Some(byte) = rest.get(4 + size_len).copied() else {
                        out.keys = cache.keys;
                        return Some(out);
                    };
                    size |= usize::from(byte & 0x7f) << (7 * size_len);
                    size_len += 1;
                    if byte & 0x80 == 0 {
                        break;
                    }
                    if size_len == 3 {
                        out.damaged = true;
                        out.keys = cache.keys;
                        return Some(out);
                    }
                }
                if size == 0 {
                    out.damaged = true;
                    break;
                }
                let Some(hdr_bytes) = (4usize + size_len).checked_add(size) else {
                    out.damaged = true;
                    break;
                };
                let Some(body) = rest.get(4..hdr_bytes) else { break };
                if le32(rest, 0) != Some(crc32(body)) {
                    out.damaged = true;
                    break;
                }
                let Some(inner) = body.get(size_len..) else {
                    out.damaged = true;
                    break;
                };
                (hdr_bytes, inner.to_vec())
            };

            let Some(data_start) = (pos as u64).checked_add(hdr_bytes as u64) else { break };
            let Some(block_data) =
                Self::parse_block(&mut out, &inner, password, data_start, &mut cache, &mut derive_fn)
            else {
                out.damaged = true;
                break;
            };
            if out.complete
                || (out.headers_encrypted && out.header_key.is_none())
                || out.members.len() >= super::MAX_ENTRIES
            {
                break;
            }
            let next = data_start.saturating_add(block_data);
            match usize::try_from(next).ok().filter(|n| *n <= data.len()) {
                Some(n) => pos = n,
                None => break,
            }
        }
        out.keys = cache.keys;
        Some(out)
    }

    fn parse_block<F>(
        out: &mut Rar5Crypt,
        inner: &[u8],
        password: Option<&str>,
        data_start: u64,
        cache: &mut Rar5KdfCache,
        derive_fn: &mut F,
    ) -> Option<u64>
    where
        F: FnMut(&str, u8, &[u8; 16], Option<PasswordCheck>) -> Option<[u8; 32]>,
    {
        let mut p = 0usize;
        let ty = vint(inner, &mut p)?;
        let flags = vint(inner, &mut p)?;
        let extra = if flags & 1 != 0 { usize::try_from(vint(inner, &mut p)?).ok()? } else { 0 };
        let data_size = if flags & 2 != 0 { vint(inner, &mut p)? } else { 0 };
        let end = inner.len().checked_sub(extra)?;
        if end < p {
            return None;
        }
        match ty {
            1 => {
                let _main = vint(inner, &mut p)?;
            }
            4 => {
                out.headers_encrypted = true;
                let body = inner.get(p..end)?;
                let check = password_check(body, false);
                out.password_check = check.or(out.password_check);
                if out.header_key.is_none()
                    && let Some(pw) = password.filter(|pw| !pw.is_empty())
                    && let Some((kdf, salt, _)) = crypt_kdf_salt_iv(body, false)
                {
                    out.header_key = derive_cached_key(cache, pw, kdf, salt, check, derive_fn);
                }
            }
            5 => out.complete = true,
            2 | 3 => {
                let file_flags = vint(inner, &mut p)?;
                let unpacked = vint(inner, &mut p)?;
                let _attributes = vint(inner, &mut p)?;
                if file_flags & 2 != 0 {
                    p = p.checked_add(4)?;
                }
                if file_flags & 4 != 0 {
                    p = p.checked_add(4)?;
                }
                let compression = vint(inner, &mut p)?;
                let _host = vint(inner, &mut p)?;
                let name_len = usize::try_from(vint(inner, &mut p)?).ok()?;
                let name_end = p.checked_add(name_len)?;
                if name_end > end {
                    return None;
                }
                let name_bytes = inner.get(p..name_end)?;
                if ty == 2 {
                    let area = inner.get(end..)?;
                    let crypt_params = rar5_record_params(area);
                    let mut iv = None;
                    let mut kdf = None;
                    let mut salt = None;
                    let mut rec_check = None;
                    if let Some((k, s, file_iv, chk)) = crypt_params {
                        iv = Some(file_iv);
                        kdf = Some(k);
                        salt = Some(s);
                        rec_check = chk;
                        out.password_check = out.password_check.or(chk);
                        if let Some(pw) = password.filter(|pw| !pw.is_empty()) {
                            let _ = derive_cached_key(cache, pw, k, s, chk, derive_fn);
                        }
                    }
                    if file_flags & 1 == 0 && out.members.len() < super::MAX_ENTRIES {
                        let raw = String::from_utf8_lossy(name_bytes).into_owned();
                        let name = super::names::clean_name(&raw).unwrap_or(raw);
                        out.members.push(Rar5Member {
                            name,
                            data_start,
                            packed_len: data_size,
                            unpacked_len: (file_flags & 8 == 0).then_some(unpacked),
                            method: ((compression >> 7) & 7) as u8,
                            split_before: flags & 0x08 != 0,
                            split_after: flags & 0x10 != 0,
                            iv,
                            kdf,
                            salt,
                            password_check: rec_check,
                        });
                    }
                }
            }
            _ => {}
        }
        Some(data_size)
    }

    pub fn members(&self) -> &[Rar5Member] {
        &self.members
    }

    pub fn member(&self, name: &str) -> Option<&Rar5Member> {
        if let Some(found) = self.members.iter().find(|m| m.name == name) {
            return Some(found);
        }
        let cleaned = super::names::clean_name(name)?;
        self.members.iter().find(|m| m.name == cleaned)
    }

    pub fn header_key(&self) -> Option<&[u8; 32]> {
        self.header_key.as_ref()
    }

    pub fn member_key(&self, member: &Rar5Member) -> Option<&[u8; 32]> {
        let kdf = member.kdf?;
        let salt = member.salt?;
        let want_check = member.password_check.map(|c| c.check);
        self.keys
            .iter()
            .find(|e| e.kdf == kdf && e.salt == salt && (want_check.is_none() || e.check == want_check))
            .map(|e| &e.key)
    }

    /// Decrypts a caller-supplied ciphertext slice described by [`Rar5Member::cipher_window`].
    pub fn decrypt_window(&self, member: &Rar5Member, window: Rar5CipherWindow, cipher: &[u8]) -> Option<Vec<u8>> {
        let key = self.member_key(member)?;
        let member_iv = member.iv?;
        if window.plain_len == 0 {
            return (window.cipher_len == 0 && cipher.is_empty()).then(Vec::new);
        }
        if cipher.len() != window.cipher_len || !window.cipher_len.is_multiple_of(16) || window.trim_start >= 16 {
            return None;
        }
        let plain = if window.includes_prev_block {
            if cipher.len() < 32 {
                return None;
            }
            let iv: [u8; 16] = cipher.get(..16)?.try_into().ok()?;
            let ct = cipher.get(16..)?;
            super::aes::decrypt_cbc(key, &iv, ct)?
        } else {
            if cipher.len() < 16 {
                return None;
            }
            super::aes::decrypt_cbc(key, &member_iv, cipher)?
        };
        let end = window.trim_start.checked_add(window.plain_len)?;
        plain.get(window.trim_start..end).map(|s| s.to_vec())
    }

    /// Seek-decrypts `len` plaintext bytes from `member` at member-relative `offset` inside full-volume `data`.
    pub fn decrypt_at(&self, data: &[u8], member: &Rar5Member, offset: u64, len: usize) -> Option<Vec<u8>> {
        let window = member.cipher_window(offset, len)?;
        let start = usize::try_from(window.volume_offset).ok()?;
        let end = start.checked_add(window.cipher_len)?;
        let cipher = data.get(start..end)?;
        self.decrypt_window(member, window, cipher)
    }
}

/// RAR3 / RAR4 key and IV derivation (`SetKey30`: 262,144 SHA-1 rounds over UTF-16LE password + 8-byte salt).
pub(crate) fn derive_rar4_key_iv(password: &str, salt: &[u8; 8]) -> ([u8; 16], [u8; 16]) {
    zipfast::crypto::derive_rar4_key_iv(password, salt)
}

const MAX_RAR4_KDF_DERIVATIONS: usize = 8;
const MAX_RAR4_ENCRYPTED_HEADERS: usize = 4_096;

/// Bounded salt-to-(key, iv) cache and per-archive header/KDF budget for RAR4 `-hp` headers and entries.
#[derive(Default)]
pub(crate) struct Rar4KeyCache {
    entries: Vec<([u8; 8], [u8; 16], [u8; 16])>,
    headers: usize,
}

impl Rar4KeyCache {
    pub(crate) fn derive(&mut self, password: &str, salt: &[u8; 8]) -> Option<([u8; 16], [u8; 16])> {
        if let Some((_, k, i)) = self.entries.iter().find(|(s, _, _)| s == salt) {
            return Some((*k, *i));
        }
        if self.entries.len() >= MAX_RAR4_KDF_DERIVATIONS {
            return None;
        }
        let (k, i) = derive_rar4_key_iv(password, salt);
        self.entries.push((*salt, k, i));
        Some((k, i))
    }
}

/// Decrypts one RAR4 `-hp` encrypted block header at `pos` (where the 8-byte salt sits).
/// The returned byte count includes the salt and padded header, relative to `pos`.
pub(crate) fn decrypt_rar4_header(
    data: &[u8],
    pos: usize,
    password: &str,
    cache: &mut Rar4KeyCache,
) -> Option<(usize, Vec<u8>, [u8; 8])> {
    if cache.headers >= MAX_RAR4_ENCRYPTED_HEADERS {
        return None;
    }
    cache.headers += 1;
    let salt: [u8; 8] = data.get(pos..pos.checked_add(8)?)?.try_into().ok()?;
    let (key, iv) = cache.derive(password, &salt)?;
    let (header, end) = zipfast::crypto::decrypt_rar4_header(data, pos + 8, &key, &iv)?;
    Some((end.checked_sub(pos)?, header, salt))
}

#[cfg(test)]
mod zipfast_header_tests {
    use super::*;

    const KEY: [u8; 32] = [0x11; 32];
    const IV: [u8; 16] = [0x22; 16];

    fn encrypted_header_with(inner: &[u8], key: &[u8; 32], iv: &[u8; 16]) -> Vec<u8> {
        let mut body = super::super::testkit::vint(inner.len() as u64);
        body.extend_from_slice(inner);
        let mut plain = crc32fast::hash(&body).to_le_bytes().to_vec();
        plain.extend(body);
        plain.resize(plain.len().next_multiple_of(16), 0);
        let mut wire = iv.to_vec();
        wire.extend(zipfast::crypto::encrypt_cbc(key, iv, &plain).unwrap());
        wire
    }

    fn encrypted_header(inner: &[u8]) -> Vec<u8> {
        encrypted_header_with(inner, &KEY, &IV)
    }

    #[test]
    fn encrypted_rar5_headers_keep_single_and_multiple_block_payloads() {
        for inner in [vec![5, 0, 0], vec![0x35; 300]] {
            let wire = encrypted_header(&inner);
            let mut article = vec![0xaa; 7];
            article.extend_from_slice(&wire);
            article.extend_from_slice(b"payload after header");
            assert_eq!(decrypt_rar5_header(&article, 7, &KEY), Ok(Some((wire.len(), inner))));
        }
    }

    #[test]
    fn encrypted_rar5_headers_distinguish_truncation_from_damage() {
        let wire = encrypted_header(&[0x35; 300]);
        for len in 0..wire.len() {
            assert_eq!(decrypt_rar5_header(&wire[..len], 0, &KEY), Ok(None), "prefix length {len}");
        }
        assert_eq!(decrypt_rar5_header(&wire, usize::MAX, &KEY), Ok(None));
        let mut bad_crc = wire.clone();
        bad_crc[0] ^= 1;
        assert_eq!(decrypt_rar5_header(&bad_crc, 0, &KEY), Err(()));
        let mut zero_size = encrypted_header(&[5, 0, 0]);
        zero_size[4] ^= 3;
        assert_eq!(decrypt_rar5_header(&zero_size, 0, &KEY), Err(()));
        let mut overlong_size = wire;
        overlong_size[5] ^= 0x80;
        overlong_size[6] ^= 0x80;
        assert_eq!(decrypt_rar5_header(&overlong_size, 0, &KEY), Err(()));
    }

    #[test]
    fn encrypted_rar5_key_derivation_keeps_article_kdf_limit() {
        assert_eq!(derive_rar5_key("password", 17, &[0; 16], None), None);
        let check = PasswordCheck::new(17, [0; 16], [0; 8]);
        assert_eq!(check.accepts("password"), None);
    }

    fn encrypted_rar4_header(plain: &[u8], salt: &[u8; 8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
        let mut padded = plain.to_vec();
        padded.resize(padded.len().next_multiple_of(16), 0);
        let mut wire = salt.to_vec();
        wire.extend(zipfast::crypto::encrypt_cbc(key, iv, &padded).unwrap());
        wire
    }

    #[test]
    fn encrypted_rar4_headers_use_relative_spans_at_embedded_offsets() {
        let salt = [0x33; 8];
        let key = [0x44; 16];
        let iv = [0x55; 16];
        let plain = super::super::testkit::r4_end();
        let wire = encrypted_rar4_header(&plain, &salt, &key, &iv);
        for offset in [0, 7, 20] {
            let mut article = vec![0xaa; offset];
            article.extend_from_slice(&wire);
            article.extend_from_slice(b"next header");
            let mut cache = Rar4KeyCache { entries: vec![(salt, key, iv)], headers: 0 };
            let (span, header, got_salt) = decrypt_rar4_header(&article, offset, "password", &mut cache).unwrap();
            assert_eq!(span, 24);
            assert_eq!(&article[offset + span..], b"next header");
            assert_eq!(&header[..7], plain);
            assert_eq!(got_salt, salt);
            for len in 0..24 {
                assert!(decrypt_rar4_header(&article[..offset + len], offset, "password", &mut cache).is_none());
            }
            // Flipping the CBC IV changes only a stored CRC byte in the first plaintext block.
            cache.entries[0].2[0] ^= 1;
            assert!(decrypt_rar4_header(&article, offset, "password", &mut cache).is_none());
        }
    }

    #[test]
    fn encrypted_rar4_listing_reaches_the_header_after_a_file_payload() {
        use super::super::testkit::{r4_block, r4_end, r4_file_fields, r4_main, rar4};

        let salt = [0x33; 8];
        let (key, iv) = derive_rar4_key_iv("password", &salt);
        let file = r4_block(0x74, 0, &r4_file_fields(b"movie.mkv", 3), Some(3));
        let mut article = rar4(&[r4_main(0x0080)]);
        article.extend(encrypted_rar4_header(&file, &salt, &key, &iv));
        article.extend_from_slice(b"abc");
        article.extend(encrypted_rar4_header(&r4_end(), &salt, &key, &iv));

        let listing = list4_with_password(&article, Some("password"));
        assert!(listing.complete && !listing.damaged);
        assert!(listing.encrypted && listing.headers_encrypted);
        assert_eq!(listing.files.len(), 1);
        assert_eq!(listing.files[0].name, "movie.mkv");
        assert_eq!(listing.files[0].size, Some(3));
    }

    fn rar5_check_for(password: &str, kdf: u8, salt: &[u8; 16]) -> PasswordCheck {
        let hash = pbkdf2_sha256(password.as_bytes(), salt, (1u32 << kdf) + 32).unwrap();
        let mut check = [0u8; 8];
        for (i, b) in hash.iter().enumerate() {
            check[i % 8] ^= b;
        }
        PasswordCheck::new(kdf, *salt, check)
    }

    fn rar5_crypt_header_with(kdf: u8, salt: &[u8; 16], check: Option<PasswordCheck>) -> Vec<u8> {
        use super::super::testkit::r5_block;

        let mut fields = vec![0u8, u8::from(check.is_some()), kdf];
        fields.extend_from_slice(salt);
        if let Some(c) = check {
            fields.extend_from_slice(&c.check);
            fields.extend_from_slice(&sha256_first4(&c.check));
        }
        r5_block(4, &fields, &[], None)
    }

    fn rar5_crypt_record_with(kdf: u8, salt: &[u8; 16], iv: &[u8; 16], check: Option<PasswordCheck>) -> Vec<u8> {
        use super::super::testkit::vint;

        let mut b = vec![1u8, 0, u8::from(check.is_some()), kdf];
        b.extend_from_slice(salt);
        b.extend_from_slice(iv);
        if let Some(c) = check {
            b.extend_from_slice(&c.check);
            b.extend_from_slice(&sha256_first4(&c.check));
        }
        [vint(b.len() as u64), b].concat()
    }

    fn rar5_encrypted_file_block(
        name: &[u8],
        plaintext: &[u8],
        key: &[u8; 32],
        kdf: u8,
        salt: &[u8; 16],
        iv: &[u8; 16],
        check: Option<PasswordCheck>,
    ) -> (Vec<u8>, Vec<u8>) {
        use super::super::testkit::{r5_block, r5_file_fields};

        let mut padded = plaintext.to_vec();
        if !padded.len().is_multiple_of(16) {
            let rem = padded.len() % 16;
            padded.resize(padded.len() + (16 - rem), 0xa7);
        }
        let cipher = zipfast::crypto::encrypt_cbc(key, iv, &padded).unwrap();
        let fields = r5_file_fields(0, name, plaintext.len() as u64);
        let extra = rar5_crypt_record_with(kdf, salt, iv, check);
        let header_only = r5_block(2, &fields, &extra, None);
        // Replace empty data flag with data_size = cipher.len(), without touching r5_block data embedding yet:
        let _ = header_only;
        let wire = r5_block(2, &fields, &extra, Some(&cipher));
        (wire, cipher)
    }

    #[test]
    fn rar5_crypt_hp_seek_and_header_key_reuse() {
        let pw = "hunter2";
        let kdf = 1u8;
        let salt = [0x42; 16];
        let iv = [0x24; 16];
        let hdr_iv = [0x55; 16];
        let check = rar5_check_for(pw, kdf, &salt);
        let key = derive_rar5_key(pw, kdf, &salt, Some(check)).unwrap();

        let plaintext: Vec<u8> = (0u8..85).map(|i| i.wrapping_mul(3).wrapping_add(7)).collect();
        let (_file_block, cipher) =
            rar5_encrypted_file_block(b"dir\\movie.mkv", &plaintext, &key, kdf, &salt, &iv, Some(check));
        let mut inner_file = Vec::new();
        {
            use super::super::testkit::r5_file_fields;
            let fields = r5_file_fields(0, b"dir\\movie.mkv", plaintext.len() as u64);
            let extra = rar5_crypt_record_with(kdf, &salt, &iv, Some(check));
            inner_file.extend(super::super::testkit::vint(2));
            inner_file.extend(super::super::testkit::vint(3)); // extra + data flags
            inner_file.extend(super::super::testkit::vint(extra.len() as u64));
            inner_file.extend(super::super::testkit::vint(cipher.len() as u64));
            inner_file.extend(fields);
            inner_file.extend(extra);
        }

        // Build inner payloads properly for main (ty=1), file (ty=2), end (ty=5).
        let enc_main_inner =
            [&super::super::testkit::vint(1)[..], &super::super::testkit::vint(0), &super::super::testkit::vint(0)]
                .concat();
        let enc_end_inner =
            [&super::super::testkit::vint(5)[..], &super::super::testkit::vint(0), &super::super::testkit::vint(0)]
                .concat();

        let mut volume = super::super::testkit::R5_MARK.to_vec();
        volume.extend(rar5_crypt_header_with(kdf, &salt, Some(check)));
        volume.extend(encrypted_header_with(&enc_main_inner, &key, &hdr_iv));
        volume.extend(encrypted_header_with(&inner_file, &key, &hdr_iv));
        let expected_data_start = volume.len() as u64;
        volume.extend(&cipher);
        volume.extend(encrypted_header_with(&enc_end_inner, &key, &hdr_iv));

        let listing = list5_with_password(&volume, Some(pw));
        assert!(listing.complete && listing.headers_encrypted && listing.files.len() == 1);

        let crypt = Rar5Crypt::parse(&volume, Some(pw)).unwrap();
        assert!(crypt.headers_encrypted);
        assert!(crypt.complete);
        assert!(!crypt.damaged);
        assert_eq!(crypt.keys.len(), 1);
        assert_eq!(crypt.header_key(), Some(&key));
        assert_eq!(crypt.members().len(), 1);

        let member = crypt.member("dir\\movie.mkv").unwrap();
        assert_eq!(member.name, "dir/movie.mkv");
        assert_eq!(member.data_start, expected_data_start);
        assert_eq!(member.packed_len, 96);
        assert_eq!(member.unpacked_len, Some(85));
        assert!(member.is_encrypted() && member.is_stored());
        assert_eq!(member.readable_len(), 85);
        assert_eq!(crypt.member_key(member), Some(&key));

        // Offset 0 full read
        assert_eq!(crypt.decrypt_at(&volume, member, 0, plaintext.len()).as_deref(), Some(plaintext.as_slice()));
        // Unaligned read within first block + spanning second block
        assert_eq!(crypt.decrypt_at(&volume, member, 5, 20).as_deref(), Some(&plaintext[5..25]));
        // Block-aligned read >= 16 uses C_{i-1} as IV
        let w_aligned = member.cipher_window(16, 32).unwrap();
        assert!(w_aligned.includes_prev_block);
        assert_eq!(w_aligned.volume_offset, expected_data_start);
        assert_eq!(w_aligned.cipher_len, 48);
        assert_eq!(crypt.decrypt_at(&volume, member, 16, 32).as_deref(), Some(&plaintext[16..48]));
        // Deep seek: blocks 2..4 never read block 0
        let w_deep = member.cipher_window(37, 18).unwrap();
        assert!(w_deep.includes_prev_block);
        assert_eq!(w_deep.volume_offset, expected_data_start + 16);
        assert_eq!(w_deep.cipher_len, 48);
        assert_eq!(w_deep.trim_start, 5);
        assert_eq!(crypt.decrypt_at(&volume, member, 37, 18).as_deref(), Some(&plaintext[37..55]));
        // Zero-length read
        assert_eq!(crypt.decrypt_at(&volume, member, 85, 0), Some(Vec::new()));

        // Debug must redact keys
        let dbg = format!("{crypt:?}");
        let hex_key: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!dbg.contains(&hex_key));

        // Streaming prefix (header only, ciphertext not in prefix) still yields member offsets and decrypt_window works!
        let prefix = &volume[..expected_data_start as usize];
        let stream_crypt = Rar5Crypt::parse(prefix, Some(pw)).unwrap();
        let stream_member = stream_crypt.member("dir/movie.mkv").unwrap();
        let w = stream_member.cipher_window(37, 18).unwrap();
        let s = w.volume_offset as usize;
        let decrypted = stream_crypt.decrypt_window(stream_member, w, &volume[s..s + w.cipher_len]).unwrap();
        assert_eq!(decrypted, &plaintext[37..55]);
    }

    #[test]
    fn rar5_crypt_p_multi_file_and_negative_cases() {
        use super::super::testkit::{r5_end, r5_file, r5_main, rar5};

        let pw = "secret-p";
        let kdf = 1u8;
        let salt = [0x71; 16];
        let iv1 = [0x12; 16];
        let iv2 = [0x34; 16];
        let check = rar5_check_for(pw, kdf, &salt);
        let key = derive_rar5_key(pw, kdf, &salt, Some(check)).unwrap();

        let p1 = b"first member payload over sixteen bytes!!";
        let p2 = b"second member payload also over sixteen bytes!!";
        let (b1, _) = rar5_encrypted_file_block(b"a.bin", p1, &key, kdf, &salt, &iv1, Some(check));
        let (b2, _) = rar5_encrypted_file_block(b"b.bin", p2, &key, kdf, &salt, &iv2, Some(check));
        let plain_file = r5_file(2, 0, b"plain.txt", &[], b"hello plain");
        let vol = rar5(&[r5_main(), b1, b2, plain_file, r5_end()]);

        let crypt = Rar5Crypt::parse(&vol, Some(pw)).unwrap();
        assert!(!crypt.headers_encrypted);
        assert!(crypt.complete);
        assert_eq!(crypt.header_key(), None);
        assert_eq!(crypt.keys.len(), 1);
        assert_eq!(crypt.members().len(), 3);

        let m1 = crypt.member("a.bin").unwrap();
        let m2 = crypt.member("b.bin").unwrap();
        let m3 = crypt.member("plain.txt").unwrap();
        assert_eq!(crypt.decrypt_at(&vol, m1, 0, p1.len()).as_deref(), Some(p1.as_slice()));
        assert_eq!(crypt.decrypt_at(&vol, m2, 7, p2.len() - 7).as_deref(), Some(&p2[7..]));
        assert!(!m3.is_encrypted());
        assert_eq!(m3.iv, None);
        assert_eq!(m3.cipher_window(0, 5), None);
        assert_eq!(crypt.decrypt_at(&vol, m3, 0, 5), None);

        // Bounds checks
        assert_eq!(crypt.decrypt_at(&vol, m1, p1.len() as u64, 1), None);
        assert_eq!(crypt.decrypt_at(&vol, m1, 0, p1.len() + 1), None);
        assert_eq!(crypt.decrypt_at(&vol, m1, p1.len() as u64 + 1, 0), None);

        // Wrong password must yield no key and refuse decryption
        let bad = Rar5Crypt::parse(&vol, Some("wrong")).unwrap();
        let bad_m1 = bad.member("a.bin").unwrap();
        assert_eq!(bad.member_key(bad_m1), None);
        assert_eq!(bad.decrypt_at(&vol, bad_m1, 0, 5), None);

        // Missing password yields layout metadata without keys
        let none = Rar5Crypt::parse(&vol, None).unwrap();
        let none_m1 = none.member("a.bin").unwrap();
        assert!(none_m1.data_start > 0 && none_m1.iv == Some(iv1));
        assert_eq!(none.member_key(none_m1), None);
        assert!(Rar5Crypt::parse(b"not-a-rar5", Some(pw)).is_none());
    }

    #[test]
    fn rar5_crypt_wrong_password_caches_failure_and_caps_kdf_budget() {
        use super::super::testkit::{r5_end, r5_main};

        let kdf = 1u8;
        let salt = [0x61; 16];
        let iv = [0x12; 16];
        let check = rar5_check_for("right-password", kdf, &salt);
        let key = derive_rar5_key("right-password", kdf, &salt, Some(check)).unwrap();

        // 12 members sharing identical encryption parameters: wrong password must run PBKDF2 once.
        let mut same_blocks = vec![r5_main()];
        for i in 0..12u8 {
            let name = format!("same_{i}.bin");
            let (b, _) =
                rar5_encrypted_file_block(name.as_bytes(), b"payload-sixteen!", &key, kdf, &salt, &iv, Some(check));
            same_blocks.push(b);
        }
        same_blocks.push(r5_end());
        let same_vol = super::super::testkit::rar5(&same_blocks);

        let mut derivations = 0usize;
        let bad_same = Rar5Crypt::parse_with_derive(&same_vol, Some("wrong"), |p, k, s, c| {
            derivations += 1;
            derive_rar5_key(p, k, s, c)
        })
        .unwrap();
        assert_eq!(derivations, 1);
        assert_eq!(bad_same.members().len(), 12);
        assert!(bad_same.members().iter().all(|m| bad_same.member_key(m).is_none()));

        // 15 members with distinct salts: failed derivations still count toward MAX_RAR5_KDF_DERIVATIONS.
        let mut distinct_blocks = vec![r5_main()];
        for i in 0..15u8 {
            let member_salt = [i; 16];
            let member_check = rar5_check_for("right-password", kdf, &member_salt);
            let member_key = derive_rar5_key("right-password", kdf, &member_salt, Some(member_check)).unwrap();
            let name = format!("dist_{i}.bin");
            let (b, _) = rar5_encrypted_file_block(
                name.as_bytes(),
                b"payload-sixteen!",
                &member_key,
                kdf,
                &member_salt,
                &iv,
                Some(member_check),
            );
            distinct_blocks.push(b);
        }
        distinct_blocks.push(r5_end());
        let distinct_vol = super::super::testkit::rar5(&distinct_blocks);

        let mut distinct_derivations = 0usize;
        let bad_distinct = Rar5Crypt::parse_with_derive(&distinct_vol, Some("wrong"), |p, k, s, c| {
            distinct_derivations += 1;
            derive_rar5_key(p, k, s, c)
        })
        .unwrap();
        assert_eq!(distinct_derivations, MAX_RAR5_KDF_DERIVATIONS);
        assert_eq!(bad_distinct.members().len(), 15);
        assert!(bad_distinct.members().iter().all(|m| bad_distinct.member_key(m).is_none()));
    }
}
