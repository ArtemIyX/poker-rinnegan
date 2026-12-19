//! Version-one exact row-key packing. Field bounds precede narrowing.
use crate::StoreError;

pub type HistoryId = u64;
pub const MAX_HISTORY_ID: HistoryId = (1 << 48) - 1;
const RESERVED_MASK: u64 = 0xe000_0000_0000_0000;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, serde::Serialize)]
#[serde(transparent)]
pub struct PackedKey(u64);

impl PackedKey {
    pub fn pack(
        history: HistoryId,
        bucket: u16,
        actor: u8,
        street: u8,
        bucket_counts: [u16; 4],
    ) -> Result<Self, StoreError> {
        if history == 0 || history > MAX_HISTORY_ID {
            return Err(StoreError::Invalid("history id outside 48-bit range"));
        }
        if actor >= 6 {
            return Err(StoreError::Invalid("actor outside six-seat range"));
        }
        if bucket_counts[0] != 169 || bucket_counts.iter().any(|&count| count == 0 || count > 256) {
            return Err(StoreError::Invalid("unsupported bucket cardinality"));
        }
        let count = *bucket_counts
            .get(usize::from(street))
            .ok_or(StoreError::Invalid("invalid street"))?;
        if bucket >= count {
            return Err(StoreError::Invalid("bucket outside street range"));
        }
        Ok(Self(
            history
                | (u64::from(bucket) << 48)
                | (u64::from(actor) << 56)
                | (u64::from(street) << 59),
        ))
    }

    pub fn decode(raw: u64, bucket_counts: [u16; 4]) -> Result<Self, StoreError> {
        if raw & RESERVED_MASK != 0 {
            return Err(StoreError::Invalid("nonzero reserved key bits"));
        }
        let key = Self(raw);
        Self::pack(
            key.history(),
            key.bucket(),
            key.actor(),
            key.street(),
            bucket_counts,
        )
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
    pub const fn history(self) -> HistoryId {
        self.0 & MAX_HISTORY_ID
    }
    pub const fn bucket(self) -> u16 {
        ((self.0 >> 48) & 0xff) as u16
    }
    pub const fn actor(self) -> u8 {
        ((self.0 >> 56) & 7) as u8
    }
    pub const fn street(self) -> u8 {
        ((self.0 >> 59) & 3) as u8
    }
    pub const fn to_le_bytes(self) -> [u8; 8] {
        self.0.to_le_bytes()
    }
}
