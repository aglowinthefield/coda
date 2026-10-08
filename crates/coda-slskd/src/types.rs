//! Types that mirror the slskd HTTP API wire format.
//!
//! Field names follow slskd's camelCase JSON output so that fixture files
//! round-trip cleanly.  The `#[serde(rename_all = "camelCase")]` attribute on
//! each struct handles the mapping.
//!
//! Sources:
//!   slskd/src/slskd/Search/API/DTO/SearchRequest.cs
//!   jpdillingham/Soulseek.NET/src/SearchResponse.cs
//!   jpdillingham/Soulseek.NET/src/File.cs
//!   jpdillingham/Soulseek.NET/src/FileAttribute.cs
//!   jpdillingham/Soulseek.NET/src/Directory.cs

use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ─────────────────────────── File attribute ─────────────────────────────────

/// FileAttributeType integers from Soulseek.NET's FileAttributeType enum.
/// 0=BitRate, 1=Length(s), 2=VariableBitRate, 4=SampleRate, 5=BitDepth.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileAttribute {
    /// Integer from the FileAttributeType enum.
    #[serde(rename = "type")]
    pub attr_type: u8,
    pub value: i32,
}

// ─────────────────────────── File ───────────────────────────────────────────

/// One file inside a search response or directory listing.
///
/// `filename` is always a Windows-style path (`\`-separated) regardless of the
/// peer's OS.  Split on `\` to derive the parent folder; splitting on `/` will
/// silently mis-group paths from macOS or Linux peers whose slskd has mapped
/// them to Windows convention.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlskdFile {
    pub code: i32,
    /// Windows-style path, e.g. `@@user\Music\Artist\Album\01 Track.flac`
    pub filename: String,
    pub size: i64,
    #[serde(default)]
    pub extension: Option<String>,
    #[serde(default)]
    pub attribute_count: i32,
    #[serde(default)]
    pub attributes: Vec<FileAttribute>,
    // Convenience fields derived from attributes by slskd.
    #[serde(default)]
    pub bit_rate: Option<i32>,
    /// Track length in seconds (FileAttributeType 1).
    #[serde(default)]
    pub length: Option<i32>,
    #[serde(default)]
    pub is_variable_bit_rate: Option<bool>,
    /// Sample rate in Hz (FileAttributeType 4).
    #[serde(default)]
    pub sample_rate: Option<i32>,
    /// Bit depth (FileAttributeType 5).
    #[serde(default)]
    pub bit_depth: Option<i32>,
}

// ─────────────────────────── Search response ────────────────────────────────

/// One peer's response to a search query.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlskdSearchResponse {
    pub username: String,
    pub token: i32,
    pub has_free_upload_slot: bool,
    pub upload_speed: i32,
    pub queue_length: i32,
    #[serde(default)]
    pub file_count: i32,
    #[serde(default)]
    pub locked_file_count: i32,
    #[serde(default)]
    pub files: Vec<SlskdFile>,
    #[serde(default)]
    pub locked_files: Vec<SlskdFile>,
}

// ─────────────────────────── Search result ──────────────────────────────────

/// The full result from `GET /api/v0/searches/{id}`.
///
/// `responses` is populated once the search is complete; while it is in
/// progress `responses` may be empty even if `responseCount > 0`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlskdSearch {
    pub id: Uuid,
    pub search_text: String,
    pub state: String,
    pub started_at: String,
    #[serde(default)]
    pub ended_at: Option<String>,
    #[serde(default)]
    pub file_count: i32,
    #[serde(default)]
    pub locked_file_count: i32,
    #[serde(default)]
    pub response_count: i32,
    #[serde(default)]
    pub responses: Vec<SlskdSearchResponse>,
}

// ─────────────────────────── Directory listing ──────────────────────────────

/// One directory from `POST /api/v0/users/{username}/directory`.
///
/// The API returns `IEnumerable<Directory>`.  Each entry corresponds to one
/// folder the peer returned; normally there is exactly one (the requested
/// folder) but a peer may return subdirectories as well.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryListing {
    pub name: String,
    #[serde(default)]
    pub file_count: i32,
    #[serde(default)]
    pub files: Vec<SlskdFile>,
}

// ─────────────────────────── Fixture format ─────────────────────────────────

/// The "correct" answer for a golden fixture: which (username, folder) pair
/// is the best match for the wanted album.
///
/// `folder` is the Windows-style path prefix shared by all files in the
/// correct candidate (i.e. `parent_of(filename)` using `\` splitting).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorrectFolder {
    pub username: String,
    /// Windows-style path, e.g. `@@peer\Music\Artist\Album`
    pub folder: String,
}

/// A golden fixture file.
///
/// Contains the search responses exactly as slskd would return them (so the
/// `responses` field can be dropped in from a live capture), plus the
/// annotation fields (`rg_mbid`, `artist`, `album`, `correct`) that the test
/// harness needs.
///
/// Optional `directory_listings` holds the result of
/// `POST /api/v0/users/{username}/directory` for each candidate in `correct`.
/// When present these replace the file list derived from search responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoldenFixture {
    /// MusicBrainz release-group MBID (UUID string).
    pub rg_mbid: String,
    pub artist: String,
    pub album: String,
    /// The search query used when capturing (may differ from "artist album").
    pub query: String,
    /// The annotated correct candidate.
    pub correct: CorrectFolder,
    /// Per-peer responses from the slskd search.
    pub responses: Vec<SlskdSearchResponse>,
    /// Optional directory listings for top candidates.
    #[serde(default)]
    pub directory_listings: Vec<DirectoryListing>,
}

/// The per-album result stored by the capture command.
/// Wraps `SlskdSearch` with the originating album metadata so fixtures can
/// be converted to `GoldenFixture` after manual annotation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchFixture {
    pub rg_mbid: String,
    pub artist: String,
    pub album: String,
    pub query: String,
    /// Raw slskd search result, including all responses.
    pub search: SlskdSearch,
}
