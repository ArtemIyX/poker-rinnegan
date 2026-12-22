//! Exact compact public histories and bounded resident storage.
#![forbid(unsafe_code)]

pub mod arena;
pub mod capacity;
mod checkpoint_path;
pub mod codec;
mod compression;
mod digest_bytes;
pub mod key;
mod layout;
pub mod numeric;
pub mod policy;
pub mod prefix;
pub mod prepare;
pub mod publish;
pub mod restore;
pub mod shard;

pub use arena::{
    ActionToken, Descriptor, F32EpochStats, FrozenStoreView, IntegerEpochStats,
    IntegerRangeDiagnostics, LogicalKey, LogicalRow, Namespace, ProbeStats, RegretView,
    ResidentStore, StoreReport, Update,
};
pub use capacity::{Ledger, ResidentLimits};
pub use key::{HistoryId, MAX_HISTORY_ID, PackedKey};
pub use layout::ActionLayoutKind;
pub use numeric::{
    F32_UPDATE_CONTRACT, F32RegretError, F32UpdateDiagnostics, INTEGER_QUANTIZER,
    INTEGER_REDUCTION, INTEGER_ROUNDING, IntegerRegretError, RegretFormat, checked_f32_conversion,
    checked_f32_update, checked_integer_update, validate_f32_execution,
};
pub use prefix::{Edge, PrefixDictionary, PrefixPlan, ROOT};
pub use prepare::{AggregateTrace, PreparedBatch};
pub use shard::{Mixer, ShardIndex};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StoreError {
    #[error("invalid resident record: {0}")]
    Invalid(&'static str),
    #[error(
        "resident capacity for {component} (shard {shard:?}): required {required}, available {available}"
    )]
    Capacity {
        component: &'static str,
        shard: Option<usize>,
        required: u64,
        available: u64,
    },
    #[error("resident numeric error: {0}")]
    Numeric(&'static str),
    #[error(transparent)]
    Integer(Box<IntegerRegretError>),
    #[error(transparent)]
    F32(Box<F32RegretError>),
    #[error("stale resident preparation")]
    Stale,
    #[error("resident allocation failed")]
    Allocation,
}

pub(crate) fn capacity_error(
    component: &'static str,
    required: usize,
    available: usize,
) -> StoreError {
    StoreError::Capacity {
        component,
        shard: None,
        required: required as u64,
        available: available as u64,
    }
}
