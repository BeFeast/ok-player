//! Keep sparse offsets identical to the source. Index reads are small and
//! random. Once the index is known, transfer only adjacent, requested blocks
//! together and give the encoder a chance to reject the source after probing.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

pub(super) const BLOCK: u64 = 1 << 20;
pub(super) const MAX_RANGE: u64 = 16 * BLOCK;
pub(super) const BUDGET: u64 = 1024 * BLOCK;

#[derive(Default)]
pub(super) struct Plan {
    pub(super) probe: BTreeSet<u64>,
    pub(super) media: BTreeSet<u64>,
}

impl Plan {
    pub(super) fn include(&mut self, start: u64, end: u64, probe: bool) -> io::Result<()> {
        if start >= end {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let blocks = if probe {
            &mut self.probe
        } else {
            &mut self.media
        };
        for block in start / BLOCK..=(end - 1) / BLOCK {
            blocks.insert(block * BLOCK);
            if blocks.len() as u64 > BUDGET / BLOCK {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
        }
        Ok(())
    }
}

pub(super) type ReadRange<'a> = dyn FnMut(u64, usize, Option<u64>) -> io::Result<Vec<u8>> + 'a;

pub(super) struct Stage<'a> {
    pub(super) length: u64,
    read: &'a mut ReadRange<'a>,
    out: &'a mut File,
    written: BTreeSet<u64>,
    current: Option<(u64, Vec<u8>)>,
}

impl<'a> Stage<'a> {
    pub(super) fn new(length: u64, read: &'a mut ReadRange<'a>, out: &'a mut File) -> Self {
        Self {
            length,
            read,
            out,
            written: BTreeSet::new(),
            current: None,
        }
    }

    // A range is never counted twice, even when the first media block also
    // contains the index, or an index lookup probes the last selected cluster.
    fn fetch(&mut self, start: u64, end: u64, total: Option<u64>) -> io::Result<Vec<u8>> {
        let count = (end - start) as usize;
        let bytes = (self.read)(start, count, total)?;
        if bytes.len() != count {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.out.seek(SeekFrom::Start(start))?;
        self.out.write_all(&bytes)?;
        Ok(bytes)
    }

    pub(super) fn bytes(&mut self, mut pos: u64, end: u64) -> io::Result<Vec<u8>> {
        if pos > end || end > self.length || end - pos > 64 * BLOCK {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut data = Vec::with_capacity((end - pos) as usize);
        while pos < end {
            let base = pos / BLOCK * BLOCK;
            if self
                .current
                .as_ref()
                .is_none_or(|(offset, _)| *offset != base)
            {
                let limit = self.length.min(base + BLOCK);
                let bytes = if self.written.insert(base) {
                    if self.written.len() as u64 > BUDGET / BLOCK {
                        return Err(io::ErrorKind::FileTooLarge.into());
                    }
                    self.fetch(base, limit, None)?
                } else {
                    let mut buffer = vec![0; (limit - base) as usize];
                    self.out.seek(SeekFrom::Start(base))?;
                    self.out.read_exact(&mut buffer)?;
                    buffer
                };
                self.current = Some((base, bytes));
            }
            let (_, bytes) = self.current.as_ref().ok_or(io::ErrorKind::InvalidData)?;
            let next = end.min(base + BLOCK);
            data.extend_from_slice(&bytes[(pos - base) as usize..(next - base) as usize]);
            pos = next;
        }
        Ok(data)
    }

    pub(super) fn transfer(
        &mut self,
        mut plan: Plan,
        preflight: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<u64> {
        plan.probe.retain(|base| !self.written.contains(base));
        plan.media
            .retain(|base| !self.written.contains(base) && !plan.probe.contains(base));
        let mut total = 0;
        for &base in self.written.iter().chain(&plan.probe).chain(&plan.media) {
            if base >= self.length {
                return Err(io::ErrorKind::InvalidData.into());
            }
            total += BLOCK.min(self.length - base);
            if total > BUDGET {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
        }
        self.out.set_len(self.length)?;
        self.copy(plan.probe, total)?;
        preflight()?;
        self.copy(plan.media, total)?;
        Ok(total)
    }

    fn copy(&mut self, blocks: BTreeSet<u64>, total: u64) -> io::Result<()> {
        let mut blocks = blocks.into_iter().peekable();
        while let Some(start) = blocks.next() {
            let mut end = start + BLOCK;
            while end - start < MAX_RANGE && blocks.next_if_eq(&end).is_some() {
                end += BLOCK;
            }
            self.fetch(start, end.min(self.length), Some(total))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_only_missing_neighbors_and_count_the_partial_tail_once() {
        let length = 40 * BLOCK + 31;
        let mut plan = Plan::default();
        plan.include(0, 3 * BLOCK, true).unwrap();
        plan.include(2 * BLOCK + 9, 4 * BLOCK, false).unwrap();
        plan.include(22 * BLOCK, length, false).unwrap();
        let mut out = tempfile::tempfile().unwrap();
        let mut requests = Vec::new();
        let mut read = |pos, size, total| {
            requests.push((pos, size as u64, total));
            Ok(vec![0x47; size])
        };
        let mut stage = Stage::new(length, &mut read, &mut out);
        stage.bytes(0, 12).unwrap();
        stage.bytes(BLOCK, BLOCK + 4).unwrap();
        assert_eq!(stage.bytes(7, 8).unwrap(), [0x47]);
        let expected = 22 * BLOCK + 31;
        assert_eq!(stage.transfer(plan, || Ok(())).unwrap(), expected);
        assert_eq!(
            requests,
            [
                (0, BLOCK, None),
                (BLOCK, BLOCK, None),
                (2 * BLOCK, BLOCK, Some(expected)),
                (3 * BLOCK, BLOCK, Some(expected)),
                (22 * BLOCK, 16 * BLOCK, Some(expected)),
                (38 * BLOCK, 2 * BLOCK + 31, Some(expected)),
            ]
        );
    }

    #[test]
    fn preflight_refusal_stops_before_large_selection() {
        let mut plan = Plan::default();
        plan.include(0, BLOCK, true).unwrap();
        plan.include(128 * BLOCK, 728 * BLOCK, false).unwrap();
        let mut out = tempfile::tempfile().unwrap();
        let mut read = |pos, size, total| {
            assert_eq!((pos, size as u64, total), (0, BLOCK, Some(601 * BLOCK)));
            Ok(vec![7; size])
        };
        let mut stage = Stage::new(BUDGET, &mut read, &mut out);
        let error = stage
            .transfer(plan, || Err(io::ErrorKind::Unsupported.into()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        out.rewind().unwrap();
        let mut first = [0; 1];
        out.read_exact(&mut first).unwrap();
        assert_eq!(first, [7]);
    }

    #[test]
    fn aggregate_budget_is_checked_before_bulk_reads() {
        let mut plan = Plan::default();
        plan.include(0, BLOCK, true).unwrap();
        plan.include(2 * BLOCK, 2 * BLOCK + BUDGET, false).unwrap();
        let mut out = tempfile::tempfile().unwrap();
        let mut read = |_, _, _| -> io::Result<Vec<u8>> { panic!("unexpected transfer") };
        let mut stage = Stage::new(2 * BUDGET, &mut read, &mut out);
        let error = stage
            .transfer(plan, || panic!("unexpected probe"))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(out.metadata().unwrap().len(), 0);
    }
}
