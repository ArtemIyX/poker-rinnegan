//! Bounded serial micro R0 reference trainer.
#![forbid(unsafe_code)]

pub mod adapter;
pub mod aggregate;
pub mod average;
pub mod averaging_window;
pub mod digest;
pub mod drift;
pub mod epoch;
pub mod map;
pub mod micro_io;
pub mod policy;
pub mod pruning;
mod reduce;
pub mod resident;
pub mod serial;
pub mod simulate;
pub mod snapshots;
#[cfg(feature = "worker-software-profile")]
mod software_profile;
pub mod targeted;
pub mod variant;
mod worker;

pub use map::{DecisionKey, PathEdge, Row, RunLimits};
pub use serial::{PassReport, RunCounters, RunIdentity, SerialRun, StreetCounters};

#[derive(Debug, thiserror::Error)]
pub enum TrainError {
    #[error("invalid micro trainer input: {0}")]
    Invalid(&'static str),
    #[error("micro trainer resource limit: {0}")]
    Limit(&'static str),
    #[error(
        "micro trainer resource limit for {component}: required {required}, available {available}"
    )]
    ResourceCapacity {
        component: &'static str,
        required: u64,
        available: u64,
    },
    #[error("micro trainer numeric error: {0}")]
    Numeric(&'static str),
    #[error(transparent)]
    Game(#[from] rinnegan_game::ActionError),
    #[error(transparent)]
    Rules(#[from] rinnegan_game::RulesError),
    #[error(transparent)]
    Observation(#[from] rinnegan_game::ObservationError),
    #[error(transparent)]
    CardInput(#[from] rinnegan_abstraction::CardIdentityError),
    #[error(transparent)]
    Menu(#[from] rinnegan_abstraction::MenuError),
    #[error(transparent)]
    Artifact(#[from] rinnegan_abstraction::artifact::ArtifactError),
    #[error(transparent)]
    Cfr(#[from] rinnegan_cfr::CfrError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Store(#[from] rinnegan_store::StoreError),
}
