//! Additive runtime controls for bounded blueprint inference.
use serde::{Deserialize, Serialize};

use crate::compact_index::ReaderOptions;

pub(crate) const MIB: usize = 1024 * 1024;
pub const WORKER_STACK_BYTES: usize = 2 * MIB;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeBackend {
    #[default]
    File,
    Resident,
    Mapped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheStrategy {
    #[default]
    LinearFifo,
    WorkerLocal,
    ShardedShared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeOptions {
    pub reader: ReaderOptions,
    pub backend: RuntimeBackend,
    pub cache_strategy: CacheStrategy,
    pub workers: usize,
    pub memory_bytes: usize,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            reader: ReaderOptions::default(),
            backend: RuntimeBackend::File,
            cache_strategy: CacheStrategy::LinearFifo,
            workers: 1,
            memory_bytes: 448 * MIB,
        }
    }
}
