//! Types that mirror the slskd HTTP API wire format.
//!
//! Field names follow slskd's camelCase JSON output so that fixture files
//! round-trip cleanly.  The `#[serde(rename_all = "camelCase")]` attribute on
//! each struct handles the mapping.
//!
//! Checked against `slskd-openapi.json` (slskd 0.26.1) where the spec has a
//! schema: `SearchRequest`, `Soulseek.File`, `Soulseek.FileAttribute`,
//! `Soulseek.Directory`, `ServerState`.  The search endpoints declare no
//! response schema, so `SlskdSearch` and `SlskdSearchResponse` follow a
//! captured 0.26.1 response and the source files below.
//!
//! Sources:
//!   slskd/src/slskd/Search/API/DTO/SearchRequest.cs
//!   jpdillingham/Soulseek.NET/src/SearchResponse.cs
//!   jpdillingham/Soulseek.NET/src/File.cs
//!   jpdillingham/Soulseek.NET/src/FileAttribute.cs
//!   jpdillingham/Soulseek.NET/src/Directory.cs

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// The spec marks `filename`, `files` and `attributes` nullable; treat `null`
/// as empty so one malformed peer entry can't fail a whole search page.
fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

// ─────────────────────────── Search request ─────────────────────────────────

/// Body of `POST /api/v0/searches` (`slskd.Search.API.SearchRequest`).
///
/// Every field is optional on the wire; we always send all of them so the
/// server's defaults (responseLimit 100, no speed/queue filter) never apply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    /// Minted by us, so the id is known before the POST and a retried POST
    /// after a 429 reuses it.
    pub id: Uuid,
    pub search_text: String,
    /// Milliseconds, despite the spec's "in seconds" (default 15, min 5).
    /// slskd 0.26.2 hands the value to Soulseek.NET unscaled: a live search
    /// sent with 20 ended `Completed, TimedOut` 25 ms after it started, with
    /// no responses, for every query; the same query with 20000 ran 23 s and
    /// returned 31 responses (M3 acceptance, docs/acceptance/m3.md).
    pub search_timeout: u32,
    pub filter_responses: bool,
    /// Server-side drop of responses with fewer files; set from MB's minimum
    /// track count across the release group.
    pub minimum_response_file_count: u32,
    /// Bytes per second.
    pub minimum_peer_upload_speed: u32,
    pub maximum_peer_queue_length: u32,
    pub response_limit: u32,
    pub file_limit: u32,
}

impl SearchRequest {
    /// A request with a fresh id and the plan §Stage 4 defaults.
    pub fn new(search_text: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            search_text: search_text.into(),
            search_timeout: 20_000,
            filter_responses: true,
            minimum_response_file_count: 1,
            minimum_peer_upload_speed: 30_000,
            maximum_peer_queue_length: 500,
            response_limit: 250,
            file_limit: 10_000,
        }
    }
}

// ─────────────────────────── Server state ───────────────────────────────────

/// `GET /api/v0/server` (`slskd.Core.API.ServerState`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerState {
    /// `SoulseekClientStates` flags as a string, e.g. `"Connected, LoggedIn"`.
    pub state: String,
    pub is_connected: bool,
    pub is_logged_in: bool,
}

// ─────────────────────────── File attribute ─────────────────────────────────

/// `attr_type` for any attribute outside Soulseek.NET's enum.
pub const ATTR_TYPE_UNKNOWN: u8 = u8::MAX;

/// FileAttributeType integers from Soulseek.NET's FileAttributeType enum.
/// 0=BitRate, 1=Length(s), 2=VariableBitRate, 3=Encoder, 4=SampleRate,
/// 5=BitDepth; [`ATTR_TYPE_UNKNOWN`] for anything else.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileAttribute {
    /// Integer from the FileAttributeType enum.
    #[serde(rename = "type", deserialize_with = "attr_type_from_wire")]
    pub attr_type: u8,
    pub value: i32,
}

/// slskd serialises enums by name (the spec's `FileAttributeType` is a string
/// enum, as `state` is on the wire), while the golden fixtures were generated
/// with the integers.  Accept both; store the integer.  Never errors: the
/// type is a peer-supplied `uint`, and .NET writes values outside the enum
/// as bare numbers, so one odd peer would otherwise fail the whole page.
fn attr_type_from_wire<'de, D: Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Wire {
        Int(i64),
        Name(String),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Wire::deserialize(d)? {
        Wire::Int(n @ 0..=5) => n as u8,
        Wire::Name(name) => match name.as_str() {
            "BitRate" => 0,
            "Length" => 1,
            "VariableBitRate" => 2,
            "Encoder" => 3,
            "SampleRate" => 4,
            "BitDepth" => 5,
            _ => ATTR_TYPE_UNKNOWN,
        },
        Wire::Int(_) | Wire::Other(_) => ATTR_TYPE_UNKNOWN,
    })
}

/// Attributes are informational (slskd already derives `length` and friends),
/// so an entry that still fails to parse, e.g. a `value` beyond `i32`, is
/// dropped rather than failing the page.  `null` is an empty list.
fn lenient_attributes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<FileAttribute>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Ok(FileAttribute),
        Bad(serde::de::IgnoredAny),
    }
    let entries = Option::<Vec<Entry>>::deserialize(d)?.unwrap_or_default();
    Ok(entries
        .into_iter()
        .filter_map(|e| match e {
            Entry::Ok(a) => Some(a),
            Entry::Bad(_) => None,
        })
        .collect())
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
    #[serde(default, deserialize_with = "null_as_default")]
    pub filename: String,
    pub size: i64,
    #[serde(default)]
    pub extension: Option<String>,
    #[serde(default)]
    pub attribute_count: i32,
    #[serde(default, deserialize_with = "lenient_attributes")]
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
    #[serde(default, deserialize_with = "null_as_default")]
    pub files: Vec<SlskdFile>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub locked_files: Vec<SlskdFile>,
}

// ─────────────────────────── Search result ──────────────────────────────────

/// The result of `GET /api/v0/searches/{id}`.
///
/// `responses` is empty unless the request passed `includeResponses=true`;
/// fetch them separately with `SlskdClient::get_search_responses`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlskdSearch {
    pub id: Uuid,
    pub search_text: String,
    /// `SearchStates` flags as a string, e.g. `"Completed, Succeeded"`.
    pub state: String,
    #[serde(default)]
    pub is_complete: bool,
    #[serde(default)]
    pub token: i32,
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
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(default)]
    pub file_count: i32,
    #[serde(default, deserialize_with = "null_as_default")]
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
