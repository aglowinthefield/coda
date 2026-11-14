//! slskd HTTP API types and client.
//!
//! Types mirror the slskd API wire format exactly (camelCase JSON) so that
//! fixture files are usable as-is from `GET /api/v0/searches/{id}` and
//! `POST /api/v0/users/{username}/directory`.
//!
//! Only read-only endpoints are modelled on `SlskdClient`.  Enqueue / cancel /
//! delete belong to M4 and are reachable only through `gate::WriteGate`.

pub mod client;
pub mod files;
pub mod gate;
pub mod grouper;
pub mod score;
pub mod transfers;
pub mod types;

pub use client::{RetryPolicy, SearchError, SlskdClient};
pub use files::DirectoryDelete;
pub use gate::{ACQUISITION_PAUSED_KEY, SlskdWriter, WriteGate, WriteGateError};
pub use transfers::{
    Batch, DirectoryComplete, ENQUEUE_TIMEOUT, EnqueueBatchRequest, EnqueueFailure, EnqueueFile,
    EnqueueOptions, EnqueueOutcome, EventRecord, Transfer, UserTransfers,
};
pub use types::{
    DirectoryListing, GoldenFixture, SearchFixture, SearchRequest, ServerState, SlskdFile,
    SlskdSearch, SlskdSearchResponse,
};
