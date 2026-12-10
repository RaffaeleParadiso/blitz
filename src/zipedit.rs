//! Putting a zip together from the entries of another, without unpacking.
//!
//! The zip library can copy an entry from one archive into a new one, but it
//! describes the entry afresh from the few things it understands, and the
//! rest is lost: the mark that says an entry is encrypted (which leaves the
//! entry unreadable), exact time stamps, owners, whatever else a program
//! stored with it. Here an entry moves as the bytes it is. Only what has to
//! change is touched: where the entry sits in the file and, when it is
//! renamed, its name.
//!
//! A zip is a row of entries, each a small header followed by its data, and
//! at the end a table of contents with one record per entry that says where
//! the entry starts. [`read`] takes in the table; [`Splice`] writes a new
//! archive from entries it is handed.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;
const END64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
/// In a 32-bit field: "the real value is in the entry's large-file block".
const MAX32: u64 = 0xFFFF_FFFF;
/// The block of an entry's "extra" data that holds sizes and positions too big for 32 bits.
const LARGE: u16 = 0x0001;
/// The block that repeats the name in Unicode; it would contradict a new name.
const UNICODE_NAME: u16 = 0x7075;
/// Names and comments of this entry are UTF-8.
const UTF8: u16 = 1 << 11;

fn bad(why: &str) -> io::Error {
    io::Error::other(format!("this zip cannot be changed ({why})"))
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let mut eight = [0u8; 8];
    eight.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(eight)
}

/// The blocks of an entry's "extra" data as (kind, contents); None when the
/// data is not made of whole blocks.
fn blocks(extra: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut found = Vec::new();
    let mut rest = extra;
    while !rest.is_empty() {
        if rest.len() < 4 {
            return None;
        }
        let len = u16_at(rest, 2) as usize;
        found.push((u16_at(rest, 0), rest.get(4..4 + len)?));
        rest = &rest[4 + len..];
    }
    Some(found)
}

/// `extra` without its blocks of one kind.
fn without(extra: &[u8], kind: u16) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(extra.len());
    for (id, data) in blocks(extra).ok_or_else(|| bad("an entry carries data in a form that is not understood"))? {
        if id != kind {
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&(data.len() as u16).to_le_bytes());
            out.extend_from_slice(data);
        }
    }
    Ok(out)
}

/// One entry, as the table of contents records it.
pub struct Record {
    /// The 46 bytes every record starts with.
    fixed: [u8; 46],
    name: Vec<u8>,
    extra: Vec<u8>,
    comment: Vec<u8>,
    /// Where the entry starts in the file, and where the next thing starts.
    offset: u64,
    end: u64,
    packed: u64,
    size: u64,
}

impl Record {
    /// The entry's name, read the way the format says: UTF-8 when marked so,
    /// else the character set of the IBM PC.
    pub fn name(&self) -> String {
        if u16_at(&self.fixed, 8) & UTF8 != 0 || self.name.is_ascii() {
            String::from_utf8_lossy(&self.name).into_owned()
        } else {
            self.name.iter().map(|&byte| ibm_pc(byte)).collect()
        }
    }

    pub fn encrypted(&self) -> bool {
        u16_at(&self.fixed, 8) & 1 != 0
    }

    /// The record as it is.
    fn bytes(&self) -> Vec<u8> {
        [&self.fixed[..], &self.name, &self.extra, &self.comment].concat()
    }

    /// The record for the same entry at another place in the file, under
    /// another name if one is given.
    fn moved(&self, offset: u64, rename: Option<&str>) -> io::Result<Vec<u8>> {
        let mut fixed = self.fixed;
        let mut extra = self.extra.clone();
        let name = match rename {
            Some(new) => {
                extra = without(&extra, UNICODE_NAME)?;
                if !new.is_ascii() {
                    let flags = u16_at(&fixed, 8) | UTF8;
                    fixed[8..10].copy_from_slice(&flags.to_le_bytes());
                }
                new.as_bytes()
            }
            None => &self.name,
        };
        let was_large = u64::from(u32_at(&fixed, 42)) == MAX32;
        if was_large || offset >= MAX32 {
            // The large-file block holds, in this order, each of size, packed
            // size and position whose 32-bit field says "look there".
            let mut large = Vec::new();
            if u64::from(u32_at(&fixed, 24)) == MAX32 {
                large.extend_from_slice(&self.size.to_le_bytes());
            }
            if u64::from(u32_at(&fixed, 20)) == MAX32 {
                large.extend_from_slice(&self.packed.to_le_bytes());
            }
            if offset >= MAX32 {
                large.extend_from_slice(&offset.to_le_bytes());
                fixed[42..46].copy_from_slice(&(MAX32 as u32).to_le_bytes());
                if u16_at(&fixed, 6) < 45 {
                    fixed[6..8].copy_from_slice(&45u16.to_le_bytes()); // "needs a program that knows large files"
                }
            } else {
                fixed[42..46].copy_from_slice(&(offset as u32).to_le_bytes());
            }
            extra = without(&extra, LARGE)?;
            if !large.is_empty() {
                extra.extend_from_slice(&LARGE.to_le_bytes());
                extra.extend_from_slice(&(large.len() as u16).to_le_bytes());
                extra.extend_from_slice(&large);
            }
        } else {
            fixed[42..46].copy_from_slice(&(offset as u32).to_le_bytes());
        }
        let (name_len, extra_len) = (u16::try_from(name.len()), u16::try_from(extra.len()));
        let (Ok(name_len), Ok(extra_len)) = (name_len, extra_len) else { return Err(io::Error::new(io::ErrorKind::InvalidInput, "that name is too long for a zip")) };
        fixed[28..30].copy_from_slice(&name_len.to_le_bytes());
        fixed[30..32].copy_from_slice(&extra_len.to_le_bytes());
        Ok([&fixed[..], name, &extra, &self.comment].concat())
    }
}

/// The upper half of the character set of the IBM PC ("code page 437"), in
/// which zip names are written unless they are marked as UTF-8.
const IBM_PC_UPPER: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn ibm_pc(byte: u8) -> char {
    if byte < 0x80 { char::from(byte) } else { IBM_PC_UPPER.chars().nth(usize::from(byte) - 0x80).unwrap_or('?') }
}

/// A zip's table of contents.
pub struct Contents {
    pub records: Vec<Record>,
    /// Where the table starts, which is where the entries end.
    start: u64,
    /// The note a zip can carry at its very end.
    pub comment: Vec<u8>,
}

/// Reads the table of contents of the zip in `file`. An archive laid out in
/// a way this module does not handle (split over several files, with an
/// encrypted table, with a program in front of it) is refused, not guessed at.
pub fn read(file: &mut File) -> io::Result<Contents> {
    let len = file.seek(SeekFrom::End(0))?;
    if len < 22 {
        return Err(bad("it is not a complete zip"));
    }
    // The end record is the last thing in the file but for a note of up to
    // 65535 bytes; in front of it there may be a pointer to its large form.
    let tail_len = len.min(22 + 0xFFFF + 20) as usize;
    let tail_start = len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;
    let at = (0..=tail_len - 22)
        .rev()
        .find(|&i| u32_at(&tail, i) == END && i + 22 + usize::from(u16_at(&tail, i + 20)) == tail_len)
        .ok_or_else(|| bad("it has no table of contents"))?;
    let comment = tail[at + 22..].to_vec();
    let mut several = u16_at(&tail, at + 4) != 0 || u16_at(&tail, at + 6) != 0;
    let mut count = u64::from(u16_at(&tail, at + 10));
    let mut size = u64::from(u32_at(&tail, at + 12));
    let mut start = u64::from(u32_at(&tail, at + 16));
    let mut table_end = tail_start + at as u64;

    if at >= 20 && u32_at(&tail, at - 20) == LOCATOR64 {
        let large_at = u64_at(&tail, at - 12);
        let mut large = [0u8; 56];
        let readable = large_at.checked_add(56).is_some_and(|end| end <= len) && file.seek(SeekFrom::Start(large_at)).is_ok() && file.read_exact(&mut large).is_ok();
        if readable && u32_at(&large, 0) == END64 {
            several = u32_at(&large, 16) != 0 || u32_at(&large, 20) != 0;
            count = u64_at(&large, 32);
            size = u64_at(&large, 40);
            start = u64_at(&large, 48);
            table_end = large_at;
        }
    }
    if several {
        return Err(bad("it is split over several files"));
    }
    if start.checked_add(size) != Some(table_end) || size > 1 << 31 {
        return Err(bad("it is laid out in an unusual way"));
    }

    let mut table = vec![0u8; size as usize];
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(&mut table)?;
    let mut records = Vec::new();
    let mut at = 0usize;
    for _ in 0..count {
        if table.len() < at + 46 || u32_at(&table, at) != CENTRAL {
            return Err(bad("its table of contents is damaged"));
        }
        let mut fixed = [0u8; 46];
        fixed.copy_from_slice(&table[at..at + 46]);
        let (name_len, extra_len, comment_len) = (usize::from(u16_at(&fixed, 28)), usize::from(u16_at(&fixed, 30)), usize::from(u16_at(&fixed, 32)));
        let next = at + 46 + name_len + extra_len + comment_len;
        if table.len() < next {
            return Err(bad("its table of contents is damaged"));
        }
        let name = table[at + 46..at + 46 + name_len].to_vec();
        let extra = table[at + 46 + name_len..at + 46 + name_len + extra_len].to_vec();
        let comment = table[at + 46 + name_len + extra_len..next].to_vec();
        at = next;
        if u16_at(&fixed, 8) & (1 << 13) != 0 {
            return Err(bad("its table of contents is encrypted"));
        }

        let mut size = u64::from(u32_at(&fixed, 24));
        let mut packed = u64::from(u32_at(&fixed, 20));
        let mut offset = u64::from(u32_at(&fixed, 42));
        let mut disk = u32::from(u16_at(&fixed, 34));
        let large = blocks(&extra).and_then(|all| all.into_iter().find(|(id, _)| *id == LARGE).map(|(_, data)| data.to_vec()));
        if let Some(large) = large {
            let mut rest = &large[..];
            for value in [&mut size, &mut packed, &mut offset] {
                if *value == MAX32 {
                    if rest.len() < 8 {
                        return Err(bad("its table of contents is damaged"));
                    }
                    *value = u64_at(rest, 0);
                    rest = &rest[8..];
                }
            }
            if disk == 0xFFFF && rest.len() >= 4 {
                disk = u32_at(rest, 0);
            }
        }
        if disk != 0 {
            return Err(bad("it is split over several files"));
        }
        records.push(Record { fixed, name, extra, comment, offset, end: 0, packed, size });
    }
    if at != table.len() {
        return Err(bad("it is laid out in an unusual way"));
    }

    // An entry reaches up to where the next one starts. That takes along
    // whatever follows its data (a trailer with the sizes, padding) without
    // having to know what it is.
    let mut starts: Vec<u64> = records.iter().map(|r| r.offset).collect();
    starts.sort_unstable();
    if starts.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(bad("two of its entries share their data"));
    }
    for record in &mut records {
        let next = starts.partition_point(|&s| s <= record.offset);
        record.end = starts.get(next).copied().unwrap_or(start);
        if record.end > start || record.end - record.offset < 30 {
            return Err(bad("its table of contents is damaged"));
        }
    }
    Ok(Contents { records, start, comment })
}

/// A zip being written from entries that already exist as bytes.
pub struct Splice {
    out: File,
    /// How far the file has been written.
    at: u64,
    /// The table of contents so far.
    table: Vec<u8>,
    count: u64,
}

impl Splice {
    /// Starts a zip in the empty file `out` (which must be open for reading too).
    pub fn new(out: File) -> Self {
        Splice { out, at: 0, table: Vec::new(), count: 0 }
    }

    /// Copies one entry of the zip `source` over, under the name `rename` if
    /// one is given. A cancel ends it with an error.
    pub fn copy(&mut self, source: &mut File, record: &Record, rename: Option<&str>, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
        let misplaced = || bad("an entry is not where the table of contents says");
        source.seek(SeekFrom::Start(record.offset))?;
        let mut head = [0u8; 30];
        source.read_exact(&mut head)?;
        let (name_len, extra_len) = (u64::from(u16_at(&head, 26)), u64::from(u16_at(&head, 28)));
        let span = record.end - record.offset;
        if u32_at(&head, 0) != LOCAL || span < 30 + name_len + extra_len {
            return Err(misplaced());
        }
        let table_entry = record.moved(self.at, rename)?;
        // How long the entry is in the new file.
        let mut written = span;
        let rest = match rename {
            None => {
                self.out.write_all(&head)?;
                span - 30
            }
            Some(new) => {
                // The header in front of the data repeats the name.
                let mut old = vec![0u8; (name_len + extra_len) as usize];
                source.read_exact(&mut old)?;
                let extra = without(&old[name_len as usize..], UNICODE_NAME)?;
                let (Ok(new_len), Ok(new_extra_len)) = (u16::try_from(new.len()), u16::try_from(extra.len())) else {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "that name is too long for a zip"));
                };
                head[26..28].copy_from_slice(&new_len.to_le_bytes());
                head[28..30].copy_from_slice(&new_extra_len.to_le_bytes());
                if !new.is_ascii() {
                    let flags = u16_at(&head, 6) | UTF8;
                    head[6..8].copy_from_slice(&flags.to_le_bytes());
                }
                self.out.write_all(&head)?;
                self.out.write_all(new.as_bytes())?;
                self.out.write_all(&extra)?;
                written = span + new.len() as u64 + extra.len() as u64 - name_len - extra_len;
                span - 30 - name_len - extra_len
            }
        };
        let mut buffer = vec![0u8; 256 * 1024];
        let mut left = rest;
        while left > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let want = left.min(buffer.len() as u64) as usize;
            source.read_exact(&mut buffer[..want]).map_err(|_| misplaced())?;
            self.out.write_all(&buffer[..want])?;
            left -= want as u64;
            done_bytes.fetch_add(want as u64, Ordering::Relaxed);
        }
        self.at += written;
        self.table.extend_from_slice(&table_entry);
        self.count += 1;
        Ok(())
    }

    /// Lets something else append entries: `write` is handed the file, with
    /// everything so far in it, and writes a zip of its own from there on
    /// (entries, then a table of contents for just those). Its entries
    /// become part of this archive; its table is taken in and cut off.
    pub fn append_with(&mut self, write: impl FnOnce(&File) -> io::Result<()>) -> io::Result<()> {
        self.out.seek(SeekFrom::Start(self.at))?;
        write(&self.out)?;
        self.out.flush()?;
        let added = read(&mut self.out)?;
        if added.records.iter().any(|record| record.offset < self.at) {
            return Err(bad("the added files were not written where they belong"));
        }
        for record in &added.records {
            self.table.extend_from_slice(&record.bytes());
        }
        self.count += added.records.len() as u64;
        self.at = added.start;
        self.out.set_len(self.at)?;
        self.out.seek(SeekFrom::Start(self.at))?;
        Ok(())
    }

    /// Writes the table of contents and the end of the archive.
    pub fn finish(mut self, comment: &[u8]) -> io::Result<()> {
        let (start, size) = (self.at, self.table.len() as u64);
        let mut end = std::mem::take(&mut self.table);
        if self.count >= 0xFFFF || size >= MAX32 || start >= MAX32 {
            // The large form of the end record, and the pointer to it.
            let large_at = start + size;
            end.extend_from_slice(&END64.to_le_bytes());
            end.extend_from_slice(&44u64.to_le_bytes());
            end.extend_from_slice(&45u16.to_le_bytes());
            end.extend_from_slice(&45u16.to_le_bytes());
            end.extend_from_slice(&0u32.to_le_bytes());
            end.extend_from_slice(&0u32.to_le_bytes());
            end.extend_from_slice(&self.count.to_le_bytes());
            end.extend_from_slice(&self.count.to_le_bytes());
            end.extend_from_slice(&size.to_le_bytes());
            end.extend_from_slice(&start.to_le_bytes());
            end.extend_from_slice(&LOCATOR64.to_le_bytes());
            end.extend_from_slice(&0u32.to_le_bytes());
            end.extend_from_slice(&large_at.to_le_bytes());
            end.extend_from_slice(&1u32.to_le_bytes());
        }
        let comment = &comment[..comment.len().min(0xFFFF)];
        end.extend_from_slice(&END.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        end.extend_from_slice(&(self.count.min(0xFFFF) as u16).to_le_bytes());
        end.extend_from_slice(&(self.count.min(0xFFFF) as u16).to_le_bytes());
        end.extend_from_slice(&(size.min(MAX32) as u32).to_le_bytes());
        end.extend_from_slice(&(start.min(MAX32) as u32).to_le_bytes());
        end.extend_from_slice(&(comment.len() as u16).to_le_bytes());
        end.extend_from_slice(comment);
        self.out.write_all(&end)?;
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ibm_pc_character_set_is_complete() {
        assert_eq!(IBM_PC_UPPER.chars().count(), 128);
        assert_eq!(ibm_pc(b'a'), 'a');
        assert_eq!(ibm_pc(0x80), 'Ç');
        assert_eq!(ibm_pc(0x82), 'é');
        assert_eq!(ibm_pc(0xE1), 'ß');
        assert_eq!(ibm_pc(0xFF), '\u{a0}');
    }

    #[test]
    fn records_that_move_past_four_gigabytes() {
        // A plain record: 46 bytes, the name "a.txt", nothing else.
        let mut fixed = [0u8; 46];
        fixed[0..4].copy_from_slice(&CENTRAL.to_le_bytes());
        fixed[6..8].copy_from_slice(&20u16.to_le_bytes());
        fixed[20..24].copy_from_slice(&100u32.to_le_bytes());
        fixed[24..28].copy_from_slice(&300u32.to_le_bytes());
        fixed[28..30].copy_from_slice(&5u16.to_le_bytes());
        let record = Record { fixed, name: b"a.txt".to_vec(), extra: Vec::new(), comment: Vec::new(), offset: 0, end: 135, packed: 100, size: 300 };

        let near = record.moved(1000, None).unwrap();
        assert_eq!((near.len(), u32_at(&near, 42)), (51, 1000));

        // Far into a large archive the position no longer fits in 32 bits.
        let far = record.moved(5_000_000_000, None).unwrap();
        assert_eq!(u32_at(&far, 42), MAX32 as u32);
        assert_eq!(u16_at(&far, 6), 45);
        let extra = &far[51..];
        assert_eq!((u16_at(extra, 0), u16_at(extra, 2), u64_at(extra, 4)), (LARGE, 8, 5_000_000_000));
        assert_eq!(usize::from(u16_at(&far, 30)), extra.len());

        // And back: the large-file block goes away again.
        let mut fixed = [0u8; 46];
        fixed.copy_from_slice(&far[..46]);
        let moved_far = Record { fixed, name: b"a.txt".to_vec(), extra: extra.to_vec(), comment: Vec::new(), offset: 5_000_000_000, end: 5_000_000_135, packed: 100, size: 300 };
        let back = moved_far.moved(7, Some("né.txt")).unwrap();
        assert_eq!((u32_at(&back, 42), u16_at(&back, 30), u16_at(&back, 28)), (7, 0, 7));
        assert_eq!(u16_at(&back, 8) & UTF8, UTF8);
        assert_eq!(&back[46..], "né.txt".as_bytes());
    }

    #[test]
    fn extra_data_is_taken_apart_and_put_back() {
        let extra = [0x75, 0x70, 2, 0, 9, 9, 0x01, 0x00, 1, 0, 5];
        assert_eq!(without(&extra, UNICODE_NAME).unwrap(), [0x01, 0x00, 1, 0, 5]);
        assert_eq!(without(&extra, LARGE).unwrap(), [0x75, 0x70, 2, 0, 9, 9]);
        assert_eq!(without(&extra, 0x9999).unwrap(), extra);
        assert!(without(&[1, 0, 9, 0, 1], LARGE).is_err());
    }
}
