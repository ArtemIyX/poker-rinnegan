//! In-memory index derived exclusively from fully validated blueprint bytes.
use std::{collections::VecDeque, mem::size_of};

use serde::{Deserialize, Serialize};

use crate::codec::BlueprintError;

pub(crate) const MAX_ROW_BYTES: usize = 1024;
const MIB: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IndexLayout {
    #[default]
    Legacy,
    SharedChecksum,
    Relative32,
    Relative16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReaderOptions {
    pub layout: IndexLayout,
    pub block_rows: usize,
    pub cache_mib: usize,
}

impl Default for ReaderOptions {
    fn default() -> Self {
        Self {
            layout: IndexLayout::Legacy,
            block_rows: 64,
            cache_mib: 0,
        }
    }
}

impl ReaderOptions {
    pub(crate) fn validate(self) -> Result<(), BlueprintError> {
        if !matches!(self.block_rows, 8 | 16 | 32 | 64 | 128 | 256)
            || !matches!(self.cache_mib, 0 | 4 | 16)
            || (self.layout == IndexLayout::Legacy && self.cache_mib != 0)
        {
            return Err(BlueprintError::Invalid("reader options"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReadStatistics {
    pub bytes_read: u64,
    pub block_checks: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub peak_cache_bytes: usize,
    pub duplicate_loads: u64,
    pub lock_wait_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReaderMemory {
    pub index_bytes: usize,
    pub cache_bytes: usize,
    pub scratch_bytes: usize,
    pub peak_cache_bytes: usize,
    pub payload_bytes: usize,
    pub mapped_bytes: usize,
    pub worker_stack_bytes: usize,
    pub worker_scratch_bytes: usize,
    pub worker_cache_budget: usize,
}

#[derive(Debug)]
pub(crate) struct RowIndex {
    pub offset: u64,
    pub checksum: [u8; 32],
}

#[derive(Debug)]
enum Offsets {
    Shared(Vec<u64>),
    Relative32(Vec<u32>),
    Relative16(Vec<u16>),
}

fn reserve<T>(count: usize, budget: usize) -> Result<Vec<T>, BlueprintError> {
    if count
        .checked_mul(size_of::<T>())
        .is_none_or(|bytes| bytes > budget)
    {
        return Err(BlueprintError::Capacity("index"));
    }
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| BlueprintError::Capacity("index"))?;
    if values.capacity() * size_of::<T>() > budget {
        return Err(BlueprintError::Capacity("index"));
    }
    Ok(values)
}

impl Offsets {
    fn len(&self) -> usize {
        match self {
            Self::Shared(values) => values.len(),
            Self::Relative32(values) => values.len(),
            Self::Relative16(values) => values.len(),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Shared(values) => values.capacity() * size_of::<u64>(),
            Self::Relative32(values) => values.capacity() * size_of::<u32>(),
            Self::Relative16(values) => values.capacity() * size_of::<u16>(),
        }
    }

    fn push(&mut self, absolute: u64, base: u64) -> Result<(), BlueprintError> {
        let relative = absolute
            .checked_sub(base)
            .ok_or(BlueprintError::Invalid("relative offset"))?;
        match self {
            Self::Shared(values) => values.push(absolute),
            Self::Relative32(values) => values.push(
                u32::try_from(relative)
                    .map_err(|_| BlueprintError::Invalid("relative32 overflow"))?,
            ),
            Self::Relative16(values) => values.push(
                u16::try_from(relative)
                    .map_err(|_| BlueprintError::Invalid("relative16 overflow"))?,
            ),
        }
        Ok(())
    }

    fn absolute(&self, index: usize, base: u64) -> Option<u64> {
        match self {
            Self::Shared(values) => values.get(index).copied(),
            Self::Relative32(values) => base.checked_add(u64::from(*values.get(index)?)),
            Self::Relative16(values) => base.checked_add(u64::from(*values.get(index)?)),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Block {
    pub first_row: usize,
    pub base: u64,
    pub end: u64,
    pub checksum: [u8; 32],
}

impl Block {
    pub fn length(&self) -> Result<usize, BlueprintError> {
        self.end
            .checked_sub(self.base)
            .and_then(|len| usize::try_from(len).ok())
            .ok_or(BlueprintError::Invalid("block length"))
    }
}

#[derive(Debug)]
pub(crate) struct CompactIndex {
    offsets: Offsets,
    pub blocks: Vec<Block>,
    pub max_block_bytes: usize,
}

impl CompactIndex {
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    pub fn bytes(&self) -> usize {
        self.offsets.bytes() + self.blocks.capacity() * size_of::<Block>()
    }

    pub fn block_for(&self, row: usize) -> Result<usize, BlueprintError> {
        if row >= self.len() {
            return Err(BlueprintError::Invalid("row index"));
        }
        self.blocks
            .partition_point(|block| block.first_row <= row)
            .checked_sub(1)
            .ok_or(BlueprintError::Invalid("block index"))
    }

    pub fn row_end(&self, ordinal: usize) -> usize {
        self.blocks
            .get(ordinal + 1)
            .map_or(self.len(), |block| block.first_row)
    }

    pub fn row_bytes<'a>(
        &self,
        ordinal: usize,
        index: usize,
        bytes: &'a [u8],
    ) -> Result<&'a [u8], BlueprintError> {
        let block = &self.blocks[ordinal];
        let last = self.row_end(ordinal);
        if index < block.first_row || index >= last {
            return Err(BlueprintError::Invalid("block row index"));
        }
        let start = self.offsets.absolute(index, block.base);
        let end = if index + 1 == last {
            Some(block.end)
        } else {
            self.offsets.absolute(index + 1, block.base)
        };
        let relative = |pos: Option<u64>| {
            pos.and_then(|pos| pos.checked_sub(block.base))
                .and_then(|pos| usize::try_from(pos).ok())
                .ok_or(BlueprintError::Invalid("block row offset"))
        };
        let start = relative(start)?;
        let end = relative(end)?;
        bytes
            .get(start..end)
            .filter(|row| !row.is_empty())
            .ok_or(BlueprintError::Invalid("block row boundary"))
    }
}

fn block_hasher(identity: &str, ordinal: usize, start: u64) -> blake3::Hasher {
    let mut hash = blake3::Hasher::new();
    hash.update(b"RNGBPL verified block v1");
    hash.update(identity.as_bytes());
    hash.update(&(ordinal as u64).to_le_bytes());
    hash.update(&start.to_le_bytes());
    hash
}

fn finish_block(mut hash: blake3::Hasher, end: u64, rows: usize) -> [u8; 32] {
    hash.update(&end.to_le_bytes());
    hash.update(&(rows as u64).to_le_bytes());
    *hash.finalize().as_bytes()
}

pub(crate) fn verify_block(
    identity: &str,
    ordinal: usize,
    block: &Block,
    rows: usize,
    bytes: &[u8],
) -> Result<(), BlueprintError> {
    let mut hash = block_hasher(identity, ordinal, block.base);
    hash.update(bytes);
    if finish_block(hash, block.end, rows) != block.checksum {
        return Err(BlueprintError::Invalid("block checksum"));
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) enum Index {
    Legacy(Vec<RowIndex>),
    Compact(CompactIndex),
}

impl Index {
    pub fn len(&self) -> usize {
        match self {
            Self::Legacy(rows) => rows.len(),
            Self::Compact(index) => index.len(),
        }
    }

    pub fn bytes(&self) -> usize {
        match self {
            Self::Legacy(rows) => rows.capacity() * size_of::<RowIndex>(),
            Self::Compact(index) => index.bytes(),
        }
    }
}

struct PendingBlock {
    first_row: usize,
    base: u64,
    end: u64,
    hash: blake3::Hasher,
}

pub(crate) struct IndexBuilder<'a> {
    index: Index,
    pending: Option<PendingBlock>,
    options: ReaderOptions,
    identity: &'a str,
    budget: usize,
    scratch_budget: usize,
}

impl<'a> IndexBuilder<'a> {
    pub fn new(
        count: usize,
        options: ReaderOptions,
        identity: &'a str,
        budget: usize,
        scratch_budget: usize,
    ) -> Result<Self, BlueprintError> {
        let index = if options.layout == IndexLayout::Legacy {
            Index::Legacy(reserve(count, budget)?)
        } else {
            let offsets = match options.layout {
                IndexLayout::SharedChecksum => Offsets::Shared(reserve(count, budget)?),
                IndexLayout::Relative32 => Offsets::Relative32(reserve(count, budget)?),
                IndexLayout::Relative16 => Offsets::Relative16(reserve(count, budget)?),
                IndexLayout::Legacy => unreachable!("legacy handled above"),
            };
            let blocks = reserve(count.div_ceil(options.block_rows), budget - offsets.bytes())?;
            Index::Compact(CompactIndex {
                offsets,
                blocks,
                max_block_bytes: 0,
            })
        };
        Ok(Self {
            index,
            pending: None,
            options,
            identity,
            budget,
            scratch_budget,
        })
    }

    pub fn push(&mut self, offset: u64, row: &[u8]) -> Result<(), BlueprintError> {
        let end = offset
            .checked_add(row.len() as u64)
            .ok_or(BlueprintError::Invalid("row end"))?;
        let Index::Compact(index) = &self.index else {
            if let Index::Legacy(rows) = &mut self.index {
                rows.push(RowIndex {
                    offset,
                    checksum: *blake3::hash(row).as_bytes(),
                });
            }
            return Ok(());
        };
        let count = index.len();
        let limit = if self.options.layout == IndexLayout::Relative16 {
            u64::from(u16::MAX)
        } else {
            u64::from(u32::MAX)
        };
        if self.pending.as_ref().is_some_and(|block| {
            count - block.first_row == self.options.block_rows || end - block.base > limit
        }) {
            self.seal()?;
        }
        let Index::Compact(index) = &mut self.index else {
            unreachable!("compact index")
        };
        let block = self.pending.get_or_insert_with(|| PendingBlock {
            first_row: count,
            base: offset,
            end: offset,
            hash: block_hasher(self.identity, index.blocks.len(), offset),
        });
        if block.end != offset || end - block.base > limit {
            return Err(BlueprintError::Invalid("noncontiguous block"));
        }
        if end - block.base > self.scratch_budget as u64 {
            return Err(BlueprintError::Capacity("block scratch"));
        }
        index.offsets.push(offset, block.base)?;
        block.hash.update(row);
        block.end = end;
        Ok(())
    }

    fn seal(&mut self) -> Result<(), BlueprintError> {
        let Some(block) = self.pending.take() else {
            return Ok(());
        };
        let Index::Compact(index) = &mut self.index else {
            unreachable!("compact index")
        };
        if index.blocks.len() == index.blocks.capacity() {
            let available = (self.budget - index.bytes()) / size_of::<Block>();
            let additional = available.min(index.blocks.len().max(1));
            if additional == 0 {
                return Err(BlueprintError::Capacity("block directory"));
            }
            index
                .blocks
                .try_reserve_exact(additional)
                .map_err(|_| BlueprintError::Capacity("block directory"))?;
            if index.bytes() > self.budget {
                return Err(BlueprintError::Capacity("block directory"));
            }
        }
        let block = Block {
            first_row: block.first_row,
            base: block.base,
            end: block.end,
            checksum: finish_block(block.hash, block.end, index.len() - block.first_row),
        };
        index.max_block_bytes = index.max_block_bytes.max(block.length()?);
        index.blocks.push(block);
        Ok(())
    }

    pub fn finish(mut self) -> Result<Index, BlueprintError> {
        self.seal()?;
        Ok(self.index)
    }
}

#[derive(Debug)]
struct CachedBlock {
    ordinal: usize,
    bytes: Box<[u8]>,
}

#[derive(Debug)]
pub(crate) struct BlockCache {
    entries: VecDeque<CachedBlock>,
    payload_bytes: usize,
    budget: usize,
    directory: Vec<u32>,
    stride: usize,
    head: u32,
}

impl BlockCache {
    pub fn new(cache_mib: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            payload_bytes: 0,
            budget: cache_mib * MIB,
            directory: Vec::new(),
            stride: 1,
            head: 0,
        }
    }

    pub fn indexed(budget: usize, blocks: usize, stride: usize) -> Result<Self, BlueprintError> {
        let mut cache = Self::new(0);
        cache.budget = budget;
        cache.stride = stride;
        if budget != 0 {
            cache.directory = reserve(blocks, budget)?;
            cache.directory.resize(blocks, u32::MAX);
        }
        Ok(cache)
    }

    pub fn bytes(&self) -> usize {
        self.payload_bytes
            + self.entries.capacity() * size_of::<CachedBlock>()
            + self.directory.capacity() * size_of::<u32>()
    }

    pub fn get(&self, ordinal: usize) -> Option<&[u8]> {
        if !self.directory.is_empty() {
            let ticket = *self.directory.get(ordinal / self.stride)?;
            if ticket == u32::MAX {
                return None;
            }
            return self
                .entries
                .get(ticket.wrapping_sub(self.head) as usize)
                .filter(|entry| entry.ordinal == ordinal)
                .map(|entry| entry.bytes.as_ref());
        }
        self.entries
            .iter()
            .find(|entry| entry.ordinal == ordinal)
            .map(|entry| entry.bytes.as_ref())
    }

    /// FIFO with accounted directory capacity and immutable payloads.
    pub fn insert(
        &mut self,
        ordinal: usize,
        bytes: &[u8],
        statistics: &mut ReadStatistics,
    ) -> Result<(), BlueprintError> {
        if self.budget < size_of::<CachedBlock>() + bytes.len() || self.get(ordinal).is_some() {
            return Ok(());
        }
        if self.entries.len() == self.entries.capacity() {
            let remaining = self.budget - self.bytes();
            let wanted = self.entries.len().max(1);
            let extra =
                wanted.min(remaining.saturating_sub(bytes.len()) / size_of::<CachedBlock>());
            if extra != 0 {
                self.entries
                    .try_reserve_exact(extra)
                    .map_err(|_| BlueprintError::Capacity("cache directory"))?;
                if self.bytes() > self.budget {
                    self.clear();
                    self.entries = VecDeque::new();
                    return Err(BlueprintError::Capacity("cache directory"));
                }
                statistics.peak_cache_bytes = statistics.peak_cache_bytes.max(self.bytes());
            }
        }
        while self.entries.len() == self.entries.capacity()
            || self.bytes() + bytes.len() > self.budget
        {
            let Some(entry) = self.entries.pop_front() else {
                return Ok(());
            };
            self.payload_bytes -= entry.bytes.len();
            if !self.directory.is_empty() {
                self.directory[entry.ordinal / self.stride] = u32::MAX;
                self.head = self.head.wrapping_add(1);
            }
            statistics.cache_evictions += 1;
        }
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(bytes.len())
            .map_err(|_| BlueprintError::Capacity("cache payload"))?;
        if payload.capacity() != bytes.len() {
            return Err(BlueprintError::Capacity("cache payload allocation"));
        }
        payload.extend_from_slice(bytes);
        if !self.directory.is_empty() {
            let mut ticket = self.head.wrapping_add(self.entries.len() as u32);
            // Avoid using the absent sentinel; reset the bounded cache upon wrap.
            if ticket == u32::MAX {
                self.clear();
                ticket = 0;
            }
            self.directory[ordinal / self.stride] = ticket;
        }
        self.entries.push_back(CachedBlock {
            ordinal,
            bytes: payload.into_boxed_slice(),
        });
        self.payload_bytes += bytes.len();
        statistics.peak_cache_bytes = statistics.peak_cache_bytes.max(self.bytes());
        Ok(())
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.directory.fill(u32::MAX);
        self.head = 0;
        self.payload_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative16_overflow_splits_before_truncation() {
        let options = ReaderOptions {
            layout: IndexLayout::Relative16,
            block_rows: 256,
            cache_mib: 0,
        };
        let mut builder = IndexBuilder::new(129, options, "identity", 8192, 128 * 1024).unwrap();
        let row = [9; MAX_ROW_BYTES];
        for i in 0..129 {
            builder.push(8 + i * MAX_ROW_BYTES as u64, &row).unwrap();
        }
        let Index::Compact(index) = builder.finish().unwrap() else {
            panic!("compact index")
        };
        assert_eq!(
            index
                .blocks
                .iter()
                .map(|block| block.first_row)
                .collect::<Vec<_>>(),
            [0, 63, 126]
        );
        assert_eq!(index.block_for(63).unwrap(), 1);
        assert!(index.max_block_bytes <= u16::MAX as usize);
        let bytes = row.repeat(63);
        verify_block("identity", 0, &index.blocks[0], 63, &bytes).unwrap();
        assert!(verify_block("another identity", 0, &index.blocks[0], 63, &bytes).is_err());
        assert_eq!(index.row_bytes(0, 62, &bytes).unwrap(), row);
    }

    #[test]
    fn indexed_cache_eviction_preserves_shard_ordinals() {
        let mut cache = BlockCache::indexed(256, 32, 4).unwrap();
        let mut stats = ReadStatistics::default();
        for ordinal in (2..128).step_by(4) {
            let bytes = [ordinal as u8; 45];
            cache.insert(ordinal, &bytes, &mut stats).unwrap();
            assert_eq!(cache.get(ordinal), Some(bytes.as_slice()));
            assert!(cache.get(ordinal + 1).is_none());
            assert!(cache.bytes() <= 256);
        }
        assert!(stats.cache_evictions > 0);
        assert!(cache.get(2).is_none());
        cache.clear();
        assert!(cache.get(126).is_none());
        assert!(BlockCache::indexed(127, 32, 4).is_err());
    }

    #[test]
    fn indexed_cache_ticket_wrap_invalidates_old_slots() {
        let mut cache = BlockCache::indexed(512, 16, 1).unwrap();
        cache.head = u32::MAX - 1;
        let mut stats = ReadStatistics::default();
        cache.insert(2, &[2; 32], &mut stats).unwrap();
        assert_eq!(cache.get(2), Some([2; 32].as_slice()));
        cache.insert(3, &[3; 32], &mut stats).unwrap();
        assert!(cache.get(2).is_none());
        assert_eq!(cache.get(3), Some([3; 32].as_slice()));
    }

    #[test]
    fn cache_eviction_charges_capacity() {
        let mut cache = BlockCache {
            entries: VecDeque::new(),
            payload_bytes: 0,
            budget: 128,
            ..BlockCache::new(0)
        };
        let mut stats = ReadStatistics::default();
        for ordinal in 0..20 {
            cache
                .insert(ordinal, &[ordinal as u8; 45], &mut stats)
                .unwrap();
            assert!(cache.bytes() <= 128);
        }
        assert!(stats.cache_evictions > 0);
        assert!(cache.get(0).is_none());
        assert_eq!(cache.get(19).unwrap(), [19; 45]);
        cache.clear();
        assert!(cache.get(19).is_none());
    }
}
