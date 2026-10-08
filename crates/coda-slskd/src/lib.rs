//! slskd HTTP API types and client.
//!
//! Types mirror the slskd API wire format exactly (camelCase JSON) so that
//! fixture files are usable as-is from `GET /api/v0/searches/{id}` and
//! `POST /api/v0/users/{username}/directory`.
//!
//! Only read-only endpoints are modelled here.  Enqueue / cancel / delete
//! belong to M4 and are not included.

pub mod client;
pub mod grouper;
pub mod types;

pub use types::{
    DirectoryListing, GoldenFixture, SearchFixture, SlskdFile, SlskdSearch, SlskdSearchResponse,
};
