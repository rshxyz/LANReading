use super::rar::Reader;
use lanreading::{
    Error, Result,
    comic::{MAX_ARCHIVE_ENTRIES, MAX_PAGES, PageRaster, RasterTarget, natural_cmp, visible_media},
    decoder::{ArchiveDecoder, DecoderLimit, MAX_METADATA_BYTES, MAX_RAR_BYTES, decode_member},
};
use std::{collections::BTreeSet, fs::File, os::unix::fs::FileExt, rc::Rc};

pub(super) struct Page {
    pub name: Rc<str>,
    pub size: u64,
    pub supported: bool,
    ordinal: usize,
}

pub(super) struct RarArchive {
    file: Rc<File>,
    size: u64,
    pages: Vec<Page>,
    cursor: Option<(Reader, usize)>,
}

impl ArchiveDecoder for RarArchive {
    fn open(file: File, size: u64) -> Result<Self> {
        let file = Rc::new(file);
        let mut pages = Vec::new();
        walk(file.clone(), size, false, |_, page| {
            pages.push(page);
            Ok(())
        })?;
        pages.sort_by(|a, b| natural_cmp(&a.name, &b.name).then_with(|| a.name.cmp(&b.name)));
        Ok(Self {
            file,
            size,
            pages,
            cursor: None,
        })
    }

    fn media(&self) -> Vec<u8> {
        self.pages.iter().map(|p| u8::from(p.supported)).collect()
    }

    fn read_page(&mut self, index: usize, target: RasterTarget, large: bool) -> Result<PageRaster> {
        let page = self.pages.get(index).ok_or(Error::Empty)?;
        if !page.supported {
            return Err(Error::UnsupportedPage);
        }
        // Archive order may differ from natural filename order. Reuse the
        // streaming cursor for forward reads and reset it on a backward jump.
        let (mut reader, mut next) = match self.cursor.take() {
            Some(cursor) if cursor.1 <= page.ordinal => cursor,
            _ => (Reader::open(self.file.clone(), self.size)?, 0),
        };
        loop {
            let entry = reader.next()?.ok_or(Error::Archive)?;
            if next == page.ordinal {
                if entry.directory || entry.name != page.name.as_ref() || entry.size != page.size {
                    return Err(Error::Archive);
                }
                break;
            }
            next += 1;
        }
        let result = decode_member(&mut reader, page.size, target, large);
        if result.is_ok() || matches!(result, Err(Error::LargeImage)) {
            self.cursor = Some((reader, next + 1));
        }
        result
    }
}

/// The index and the optional permanent conversion share all entry checks.
/// Only the explicit conversion may walk a solid stream, where skipping one
/// member can require decompressing the whole preceding dictionary.
pub(super) fn walk(
    file: Rc<File>,
    size: u64,
    converting: bool,
    mut visit: impl FnMut(&mut Reader, Page) -> Result<()>,
) -> Result<()> {
    let mut header = [0; 64];
    let n = file.read_at(&mut header, 0).map_err(|_| Error::Archive)?;
    let solid = solid_archive(&header[..n]).ok_or(Error::Archive)?;
    if solid && !converting {
        return Err(Error::SolidRar);
    }
    let mut reader = Reader::open(file, size)?;
    let mut names = BTreeSet::new();
    let mut pages = 0;
    let mut supported_page = false;
    let mut metadata = 0;
    let mut remaining = MAX_RAR_BYTES;
    while let Some(entry) = reader.next()? {
        let ordinal = names.len();
        if ordinal >= MAX_ARCHIVE_ENTRIES {
            return Err(DecoderLimit::ArchiveEntries.into());
        }
        metadata += entry.name.len() as u64 + 64;
        if metadata > MAX_METADATA_BYTES {
            return Err(DecoderLimit::ArchiveIndex.into());
        }
        let name: Rc<str> = Rc::from(entry.name);
        if !names.insert(name.clone()) {
            return Err(Error::UnsafePath);
        }
        remaining = remaining
            .checked_sub(entry.size)
            .ok_or(DecoderLimit::RarContents)?;
        if entry.directory {
            continue;
        }
        let Some(supported) = visible_media(&name) else {
            continue;
        };
        pages += 1;
        if pages > MAX_PAGES {
            return Err(DecoderLimit::PageCount.into());
        }
        supported_page |= supported;
        visit(
            &mut reader,
            Page {
                name,
                size: entry.size,
                supported,
                ordinal,
            },
        )?;
    }
    if !supported_page {
        return Err(Error::Empty);
    }
    Ok(())
}

// Read only enough of the main header to reject prefixes, encryption and
// multi-volume archives, and distinguish solid archives before libarchive scans.
fn solid_archive(header: &[u8]) -> Option<bool> {
    fn vint(input: &mut &[u8]) -> Option<u32> {
        let mut result = 0;
        for shift in (0..=28).step_by(7) {
            let (&b, rest) = input.split_first()?;
            *input = rest;
            if shift == 28 && b > 15 {
                return None;
            }
            result |= u32::from(b & 127) << shift;
            if b & 128 == 0 {
                return Some(result);
            }
        }
        None
    }
    if header.starts_with(b"Rar!\x1a\x07\x00") {
        let flags = *header.get(10)?;
        return (header[9] == 0x73 && flags & 0x81 == 0).then_some(flags & 8 != 0);
    }
    if !header.starts_with(b"Rar!\x1a\x07\x01\x00") {
        return None;
    }
    let mut fields = header.get(12..)?;
    let length = vint(&mut fields)?;
    if length < 3 || vint(&mut fields)? != 1 {
        return None;
    }
    let flags = vint(&mut fields)?;
    if flags & 2 != 0 {
        return None;
    }
    if flags & 1 != 0 {
        vint(&mut fields)?;
    }
    let main = vint(&mut fields)?;
    (main & 1 == 0).then_some(main & 4 != 0)
}
