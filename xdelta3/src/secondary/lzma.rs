//! xdelta3's LZMA secondary compression: each kind of section is one xz
//! stream through the whole patch, flushed at the end of each section
//! without being finished (no index or footer).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Read;
use std::rc::Rc;

use crate::{Result, corrupt};

/// LZMA dictionary a stream may use.
const XZ_MEMORY_KB: u32 = 16 * 1024;

/// Bytes handed to an xz stream as the sections arrive.
#[derive(Clone, Default)]
struct Feed(Rc<RefCell<VecDeque<u8>>>);

impl Read for Feed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut q = self.0.borrow_mut();
        let n = q.len().min(buf.len());
        for (b, x) in buf.iter_mut().zip(q.drain(..n)) {
            *b = x;
        }
        Ok(n)
    }
}

/// One kind of section through the patch: an xz stream that each section
/// continues. Exactly the section's size is read, since the stream goes on.
pub(crate) struct XzSections {
    feed: Feed,
    reader: lzma_rust2::XzReader<Feed>,
}

impl XzSections {
    pub(crate) fn new() -> Self {
        let feed = Feed::default();
        Self {
            reader: lzma_rust2::XzReader::new_mem_limit(feed.clone(), false, XZ_MEMORY_KB),
            feed,
        }
    }

    /// The `size` bytes the compressed `data` of a section holds.
    pub(crate) fn next(&mut self, data: &[u8], size: usize) -> Result<Vec<u8>> {
        self.feed.0.borrow_mut().extend(data);
        let mut out = vec![0u8; size];
        self.reader
            .read_exact(&mut out)
            .map_err(|e| corrupt(format!("decompressing a patch section: {e}")))?;
        if !self.feed.0.borrow().is_empty() {
            return Err(corrupt("compressed patch section has the wrong size"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_continue_one_stream() {
        let parts: [&[u8]; 2] = [
            b"some section bytes, some section bytes",
            b"and the next section",
        ];
        let mut xz = Vec::new();
        let mut cuts = Vec::new();
        {
            let mut w =
                lzma_rust2::XzWriter::new(&mut xz, lzma_rust2::XzOptions::default()).unwrap();
            for p in parts {
                std::io::Write::write_all(&mut w, p).unwrap();
                std::io::Write::flush(&mut w).unwrap();
                cuts.push(w.inner().len());
            }
        }
        let mut sections = XzSections::new();
        let mut start = 0;
        for (p, cut) in parts.iter().zip(cuts) {
            assert_eq!(sections.next(&xz[start..cut], p.len()).unwrap(), *p);
            start = cut;
        }

        let mut sections = XzSections::new();
        assert!(
            sections.next(&xz, parts[0].len() + 1).is_err(),
            "more bytes than the stream holds"
        );
    }
}
