//! Exact alternative action layouts. Checkpoint rows always use expanded tokens.
use std::mem::size_of;

use crate::{
    ActionToken, Descriptor, StoreError,
    arena::{ActionLayout, MAX_WIDTH},
    capacity::{add, check, product},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionLayoutKind {
    #[default]
    Wide,
    Compact,
    Occupied,
}

impl ActionLayoutKind {
    pub const fn is_wide(&self) -> bool {
        matches!(self, Self::Wide)
    }
}

type Codes = [u16; MAX_WIDTH];
// Payload-aligned code slabs grow only with initialized actions. Their entire
// directory is reserved at construction, making publication allocation-free.
const SLAB: usize = 65_536;

pub(crate) enum LayoutStorage {
    Wide(Vec<ActionLayout>),
    Compact(Vec<Codes>),
    Occupied(Vec<Vec<u16>>),
}

pub(crate) enum StagedLayout {
    Wide(ActionLayout),
    Codes(Codes),
}

pub(crate) struct LayoutGrowth {
    slabs: Vec<Vec<u16>>,
    pub allocated_after: usize,
    pub scratch: usize,
}

fn reserved<T>(count: usize) -> Result<Vec<T>, StoreError> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| StoreError::Allocation)?;
    Ok(result)
}

fn filled<T: Copy>(count: usize, value: T) -> Result<Vec<T>, StoreError> {
    let mut result = reserved(count)?;
    result.resize(count, value);
    Ok(result)
}

fn encode(action: ActionToken) -> Result<u16, StoreError> {
    match action {
        ActionToken {
            tag: 0..=2,
            total: 0,
        } => Ok(u16::from(action.tag)),
        ActionToken { tag: 3, total } if total > 0 => total
            .checked_add(2)
            .and_then(|code| u16::try_from(code).ok())
            .ok_or(StoreError::Invalid("compact raise-to total")),
        _ => Err(StoreError::Invalid("compact action")),
    }
}

fn decode(code: u16) -> ActionToken {
    match code {
        0..=2 => ActionToken {
            tag: code as u8,
            total: 0,
        },
        _ => ActionToken {
            tag: 3,
            total: u64::from(code) - 2,
        },
    }
}

impl StagedLayout {
    pub(crate) fn new(kind: ActionLayoutKind, actions: &[ActionToken]) -> Result<Self, StoreError> {
        ActionToken::validate(actions)?;
        if kind.is_wide() {
            let mut layout = [ActionToken::default(); MAX_WIDTH];
            layout[..actions.len()].copy_from_slice(actions);
            Ok(Self::Wide(layout))
        } else {
            let mut codes = [0; MAX_WIDTH];
            for (dest, action) in codes.iter_mut().zip(actions) {
                *dest = encode(*action)?;
            }
            Ok(Self::Codes(codes))
        }
    }
}

impl LayoutStorage {
    pub(crate) fn initial_bytes(
        kind: ActionLayoutKind,
        slots: usize,
        payload: usize,
    ) -> Result<usize, StoreError> {
        match kind {
            ActionLayoutKind::Wide => product(slots, size_of::<ActionLayout>()),
            ActionLayoutKind::Compact => product(slots, size_of::<Codes>()),
            ActionLayoutKind::Occupied => product(payload.div_ceil(SLAB), size_of::<Vec<u16>>()),
        }
    }

    pub(crate) fn new(
        kind: ActionLayoutKind,
        slots: usize,
        payload: usize,
    ) -> Result<Self, StoreError> {
        match kind {
            ActionLayoutKind::Wide => Ok(Self::Wide(filled(
                slots,
                [ActionToken::default(); MAX_WIDTH],
            )?)),
            ActionLayoutKind::Compact => Ok(Self::Compact(filled(slots, [0; MAX_WIDTH])?)),
            ActionLayoutKind::Occupied => Ok(Self::Occupied(reserved(payload.div_ceil(SLAB))?)),
        }
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        match self {
            Self::Wide(v) => v.capacity() * size_of::<ActionLayout>(),
            Self::Compact(v) => v.capacity() * size_of::<Codes>(),
            Self::Occupied(v) => {
                v.capacity() * size_of::<Vec<u16>>()
                    + v.iter()
                        .map(|slab| slab.capacity() * size_of::<u16>())
                        .sum::<usize>()
            }
        }
    }

    pub(crate) fn live_bytes(&self, rows: usize, values: usize) -> usize {
        match self {
            Self::Wide(_) => rows * size_of::<ActionLayout>(),
            Self::Compact(_) => rows * size_of::<Codes>(),
            Self::Occupied(v) => v.len() * size_of::<Vec<u16>>() + values * size_of::<u16>(),
        }
    }

    pub(crate) fn read(&self, flat: usize, desc: Descriptor) -> Result<ActionLayout, StoreError> {
        match self {
            Self::Wide(v) => v
                .get(flat)
                .copied()
                .ok_or(StoreError::Invalid("action layout slot")),
            Self::Compact(v) => v
                .get(flat)
                .map(|codes| codes.map(decode))
                .ok_or(StoreError::Invalid("action layout slot")),
            Self::Occupied(v) => {
                let mut layout = [ActionToken::default(); MAX_WIDTH];
                for (i, action) in layout[..desc.width()].iter_mut().enumerate() {
                    let offset = desc
                        .offset()
                        .checked_add(i)
                        .ok_or(StoreError::Numeric("action offset"))?;
                    let code = v
                        .get(offset / SLAB)
                        .and_then(|slab| slab.get(offset % SLAB))
                        .ok_or(StoreError::Invalid("uninitialized action span"))?;
                    *action = decode(*code);
                }
                Ok(layout)
            }
        }
    }

    /// Check all expanded fields, including wide/compact vacant metadata.
    /// Occupied-only layouts have no attached storage for a vacant cell.
    pub(crate) fn vacant_is_zero(&self, flat: usize) -> bool {
        match self {
            Self::Wide(v) => v[flat].iter().all(|token| *token == ActionToken::default()),
            Self::Compact(v) => v[flat] == [0; MAX_WIDTH],
            Self::Occupied(_) => true,
        }
    }

    /// Existing vacant physical cells had five default tokens in v1.
    pub(crate) fn digest_layout(&self, flat: usize, key: u64, raw: u64) -> ActionLayout {
        match self {
            Self::Wide(v) => v[flat],
            Self::Compact(v) => v[flat].map(decode),
            Self::Occupied(_) if key == 0 => [ActionToken::default(); MAX_WIDTH],
            Self::Occupied(_) => {
                let desc = Descriptor::decode(raw).expect("committed descriptor");
                self.read(flat, desc).expect("committed action layout")
            }
        }
    }

    pub(crate) fn prepare_growth(
        &self,
        next_slot: usize,
        payload: usize,
        index_base: usize,
        allocated: usize,
        index_limit: usize,
        merge_limit: usize,
    ) -> Result<LayoutGrowth, StoreError> {
        let Self::Occupied(slabs) = self else {
            return Ok(LayoutGrowth {
                slabs: Vec::new(),
                allocated_after: allocated,
                scratch: 0,
            });
        };
        check("payload", next_slot, payload)?;
        let required = next_slot.div_ceil(SLAB);
        let additional = required.saturating_sub(slabs.len());
        let scratch = product(additional, size_of::<Vec<u16>>())?;
        check("merge", scratch, merge_limit)?;
        // Price final destination capacity before taking any new buffer.
        let end = required.saturating_mul(SLAB).min(payload);
        let start = slabs.len().saturating_mul(SLAB).min(payload);
        let planned = product(end.saturating_sub(start), size_of::<u16>())?;
        check(
            "index",
            add(index_base, add(allocated, planned)?)?,
            index_limit,
        )?;
        let mut staged = reserved::<Vec<u16>>(additional)?;
        let scratch = product(staged.capacity(), size_of::<Vec<u16>>())?;
        check("merge", scratch, merge_limit)?;
        let mut allocated_after = allocated;
        for index in slabs.len()..required {
            let count = SLAB.min(payload - index * SLAB);
            let buffer = filled(count, 0)?;
            allocated_after = add(
                allocated_after,
                product(buffer.capacity(), size_of::<u16>())?,
            )?;
            check("index", add(index_base, allocated_after)?, index_limit)?;
            staged.push(buffer);
        }
        Ok(LayoutGrowth {
            slabs: staged,
            allocated_after,
            scratch,
        })
    }

    pub(crate) fn publish_growth(&mut self, growth: LayoutGrowth) {
        if let Self::Occupied(slabs) = self {
            debug_assert!(slabs.len() + growth.slabs.len() <= slabs.capacity());
            for slab in growth.slabs {
                slabs.push(slab);
            }
        }
    }

    pub(crate) fn publish(&mut self, flat: usize, desc: Descriptor, staged: StagedLayout) {
        match (self, staged) {
            (Self::Wide(v), StagedLayout::Wide(layout)) => v[flat] = layout,
            (Self::Compact(v), StagedLayout::Codes(codes)) => v[flat] = codes,
            (Self::Occupied(v), StagedLayout::Codes(codes)) => {
                for (i, code) in codes[..desc.width()].iter().enumerate() {
                    let offset = desc.offset() + i;
                    v[offset / SLAB][offset % SLAB] = *code;
                }
            }
            _ => unreachable!("staged layout matches store"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupied_action_span_crosses_slab_boundary() {
        let payload = SLAB + 3;
        let mut layout = LayoutStorage::new(ActionLayoutKind::Occupied, 1, payload).unwrap();
        let initial = layout.allocated_bytes();
        let first = layout
            .prepare_growth(SLAB, payload, 0, initial, usize::MAX, usize::MAX)
            .unwrap();
        layout.publish_growth(first);
        let old = layout.allocated_bytes();
        assert!(
            layout
                .prepare_growth(SLAB + 2, payload, 0, old, old + 1, usize::MAX)
                .is_err()
        );
        assert_eq!(layout.allocated_bytes(), old);
        let growth = layout
            .prepare_growth(SLAB + 2, payload, 0, old, usize::MAX, usize::MAX)
            .unwrap();
        let after = growth.allocated_after;
        assert_eq!(after - old, 3 * size_of::<u16>());
        layout.publish_growth(growth);
        let desc = Descriptor::pack(SLAB - 1, 3).unwrap();
        let actions = [decode(0), decode(2), decode(10_002)];
        layout.publish(
            0,
            desc,
            StagedLayout::new(ActionLayoutKind::Occupied, &actions).unwrap(),
        );
        assert_eq!(layout.read(0, desc).unwrap()[..3], actions);
        assert_eq!(layout.allocated_bytes(), after);
    }

    #[test]
    fn exact_action_codes() {
        for tag in 0..=2 {
            let action = ActionToken { tag, total: 0 };
            assert_eq!(decode(encode(action).unwrap()), action);
        }
        for total in 1..=65_533 {
            let action = ActionToken { tag: 3, total };
            assert_eq!(decode(encode(action).unwrap()), action);
        }
        for total in [0, 65_534, u64::MAX] {
            assert!(encode(ActionToken { tag: 3, total }).is_err());
        }
        assert!(encode(ActionToken { tag: 2, total: 1 }).is_err());
    }
}
