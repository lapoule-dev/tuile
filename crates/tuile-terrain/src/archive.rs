// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A survey's file delivered zipped: the one member a reader wants,
//! inflated. Only what surveys publish is read: members stored or
//! deflated, without zip64 or encryption.

use std::io::Read;

use bytes::Bytes;

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;

/// Whether `bytes` is a zip.
pub fn is_zip(bytes: &[u8]) -> bool {
    bytes.get(..4) == Some(&LOCAL.to_le_bytes()[..])
}

fn u16_at(bytes: &[u8], at: usize) -> Result<usize, String> {
    bytes
        .get(at..at + 2)
        .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
        .ok_or_else(|| "a zip cut short".into())
}

fn u32_at(bytes: &[u8], at: usize) -> Result<usize, String> {
    bytes
        .get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        .ok_or_else(|| "a zip cut short".into())
}

/// The first member of the zip `bytes` whose name ends with one of
/// `endings` (any case), inflated.
pub fn unzipped(bytes: &[u8], endings: &[&str]) -> Result<Bytes, String> {
    // The directory's end record: its last 22 bytes, unless a comment
    // follows it.
    let end = (0..bytes.len().saturating_sub(21))
        .rev()
        .take(22 + usize::from(u16::MAX))
        .find(|&at| u32_at(bytes, at).ok() == Some(END as usize))
        .ok_or("a zip without its directory")?;
    let count = u16_at(bytes, end + 10)?;
    let mut at = u32_at(bytes, end + 16)?;
    for _ in 0..count {
        if u32_at(bytes, at)? != CENTRAL as usize {
            return Err("a zip whose directory is broken".into());
        }
        let flags = u16_at(bytes, at + 8)?;
        let method = u16_at(bytes, at + 10)?;
        let packed = u32_at(bytes, at + 20)?;
        let size = u32_at(bytes, at + 24)?;
        let name_len = u16_at(bytes, at + 28)?;
        let extra = u16_at(bytes, at + 30)?;
        let comment = u16_at(bytes, at + 32)?;
        let local = u32_at(bytes, at + 42)?;
        let name = bytes
            .get(at + 46..at + 46 + name_len)
            .map(String::from_utf8_lossy)
            .ok_or("a zip cut short")?
            .to_lowercase();
        at += 46 + name_len + extra + comment;
        if !endings.iter().any(|e| name.ends_with(e)) {
            continue;
        }
        if flags & 1 != 0 {
            return Err(format!("{name}: an encrypted member"));
        }
        if u32_at(bytes, local)? != LOCAL as usize {
            return Err("a zip whose member is not where it says".into());
        }
        let data = local + 30 + u16_at(bytes, local + 26)? + u16_at(bytes, local + 28)?;
        let member = bytes.get(data..data + packed).ok_or("a zip cut short")?;
        return match method {
            0 => Ok(Bytes::copy_from_slice(member)),
            8 => {
                let mut out = Vec::with_capacity(size);
                flate2::read::DeflateDecoder::new(member)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("{name}: {e}"))?;
                Ok(Bytes::from(out))
            }
            other => Err(format!("{name}: a member packed by method {other}")),
        };
    }
    Err(format!("a zip holding no {}", endings.join(" or ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A zip of `members` (name, bytes), each deflated.
    fn zip(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for (name, data) in members {
            let mut packer =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            packer.write_all(data).unwrap();
            let packed = packer.finish().unwrap();
            let local = out.len() as u32;
            let sizes = |b: &mut Vec<u8>| {
                b.extend_from_slice(&0u32.to_le_bytes()); // crc, unchecked
                b.extend_from_slice(&(packed.len() as u32).to_le_bytes());
                b.extend_from_slice(&(data.len() as u32).to_le_bytes());
                b.extend_from_slice(&(name.len() as u16).to_le_bytes());
                b.extend_from_slice(&0u16.to_le_bytes());
            };
            out.extend_from_slice(&LOCAL.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
            sizes(&mut out);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&packed);
            directory.extend_from_slice(&CENTRAL.to_le_bytes());
            directory.extend_from_slice(&[20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
            sizes(&mut directory);
            // Comment, disk, attributes.
            directory.extend_from_slice(&[0; 10]);
            directory.extend_from_slice(&local.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let start = out.len() as u32;
        out.extend_from_slice(&directory);
        out.extend_from_slice(&END.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(members.len() as u16).to_le_bytes());
        out.extend_from_slice(&(members.len() as u16).to_le_bytes());
        out.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        out.extend_from_slice(&start.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    /// **The member asked for is inflated from a zip**, whatever stands
    /// before it; a zip without one is said.
    #[test]
    fn the_member_asked_for_is_inflated() {
        let heights = b"heights ".repeat(1000);
        let packed = zip(&[("a.tfw", b"1.0\n0.0\n"), ("DGM1_A.TIF", &heights)]);
        assert!(is_zip(&packed));
        assert_eq!(unzipped(&packed, &[".tif"]).unwrap(), heights.as_slice());
        let refused = unzipped(&packed, &[".xyz"]).unwrap_err();
        assert!(refused.contains(".xyz"), "{refused}");
        assert!(!is_zip(b"II*\0"));
    }
}
