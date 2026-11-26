//! coda's own state.
//!
//! Holds only what no other system knows: what we watch, what we want, and what
//! we did about it. Metadata lives in the MusicBrainz replica and ownership
//! lives in beets; neither is mirrored here.
//!
//! Unlike the beets library — which coda opens read-only and deliberately does
//! not reconfigure — this database is ours, so it runs in WAL mode.

pub mod backup;
pub mod clock;
pub mod disk_space;
pub mod governor;
pub mod job;
pub mod path;
pub mod pipeline;
mod store;

pub use store::{
    ACQUISITION_PAUSED_KEY, ACTIVE_GRAB_STATES, AUTO_GRAB_FLOOR_DEFAULT, AUTO_GRAB_FLOOR_KEY,
    ActivityGrab, AttemptResult, AttemptRow, CandidateContext, CandidateRow, Grab, Handoff,
    ImportRow, MAX_ACTIVE_GRABS_KEY, MAX_AUTO_GRABS_PER_DAY_KEY, NO_DURATION_EVIDENCE, NO_LIMIT,
    NewCandidate, Store, WantedItem, WantedRecord, WantedSource, WantedState,
    WantedStateHistoryRow, Watch, WatchKind,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// Raised when set_wanted_state is called with a transition not in the
    /// explicit table. The DB CHECK is a last resort; this is the real guard.
    #[error("illegal wanted state transition: {from:?} → {to:?}")]
    IllegalTransition { from: WantedState, to: WantedState },
    /// The wanted item does not exist (id was wrong or row was deleted).
    #[error("wanted item {0} not found")]
    WantedNotFound(i64),
}
