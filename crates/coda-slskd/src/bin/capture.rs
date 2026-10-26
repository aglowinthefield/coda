//! Capture real slskd search responses to JSON fixture files.
//!
//! Reads a TSV of (rg_mbid TAB artist TAB album), issues one search per album,
//! waits for completion, then writes `<out_dir>/<rg_mbid>.json`.
//!
//! The output is a `SearchFixture` (the raw capture wrapper).  To turn it into
//! a `GoldenFixture`, annotate the `correct` field by hand -- or with a helper
//! script -- and copy to `tests/fixtures/golden/`.
//!
//! Usage:
//!     coda-capture --slskd-url http://localhost:5030 \
//!                  --api-key <key>                   \
//!                  --albums data/capture-albums.tsv  \
//!                  --out fixtures/captured
//!
//! The command is read-only: it issues searches but never enqueues downloads.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use coda_slskd::client::{RetryPolicy, SlskdClient};
use coda_slskd::types::{SearchFixture, SearchRequest};

#[derive(Parser)]
#[command(
    name = "coda-capture",
    about = "Capture slskd search responses to JSON fixture files (read-only)"
)]
struct Args {
    /// slskd base URL.
    #[arg(long, env = "CODA_SLSKD_URL", default_value = "http://localhost:5030")]
    slskd_url: String,

    /// slskd API key.
    #[arg(long, env = "CODA_SLSKD_API_KEY")]
    api_key: String,

    /// TSV file: rg_mbid TAB artist TAB album (one per line, `#` lines skipped).
    #[arg(long, default_value = "data/capture-albums.tsv")]
    albums: PathBuf,

    /// Directory to write JSON fixture files into.
    #[arg(long, default_value = "fixtures/captured")]
    out: PathBuf,

    /// Search timeout in milliseconds (from time of last response); slskd
    /// passes it to Soulseek.NET unscaled, see `SearchRequest::search_timeout`.
    #[arg(long, default_value_t = 20_000)]
    search_timeout: u32,

    /// Maximum number of peer responses to accept.
    #[arg(long, default_value_t = 250)]
    response_limit: u32,

    /// Minimum files per peer response (server-side filter, saves bandwidth).
    #[arg(long, default_value_t = 2)]
    min_files: u32,

    /// Delay between searches in milliseconds (governor: 1 search / 20 s).
    #[arg(long, default_value_t = 20_000)]
    inter_search_ms: u64,

    /// Poll interval while waiting for a search to complete.
    #[arg(long, default_value_t = 2_000)]
    poll_ms: u64,

    /// Re-use an existing fixture file and skip the search.
    #[arg(long, default_value_t = false)]
    skip_existing: bool,
}

struct Album {
    rg_mbid: String,
    artist: String,
    album: String,
}

fn parse_albums(path: &PathBuf) -> Result<Vec<Album>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;

    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.splitn(3, '\t').collect();
        if cols.len() < 3 {
            eprintln!("skip malformed line: {line:?}");
            continue;
        }
        out.push(Album {
            rg_mbid: cols[0].to_string(),
            artist: cols[1].to_string(),
            album: cols[2].to_string(),
        });
    }
    Ok(out)
}

/// Construct the search query for a given album.
///
/// Uses `{artist} {album}` (step 1 of the query-escalation ladder).  The
/// capture command only issues step 1; more steps are the scorer's job.
fn query(artist: &str, album: &str) -> String {
    format!("{artist} {album}")
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    let args = Args::parse();

    std::fs::create_dir_all(&args.out)
        .with_context(|| format!("creating output dir {}", args.out.display()))?;

    let albums = parse_albums(&args.albums)?;
    println!("Capturing {} albums", albums.len());

    let client = SlskdClient::new(&args.slskd_url, &args.api_key);
    let mut searched = 0usize;
    let mut skipped = 0usize;

    for album in &albums {
        let out_path = args.out.join(format!("{}.json", album.rg_mbid));

        if args.skip_existing && out_path.exists() {
            skipped += 1;
            continue;
        }

        let q = query(&album.artist, &album.album);
        println!("[{}/{}] Searching: {q}", searched + 1, albums.len());

        let req = SearchRequest {
            search_timeout: args.search_timeout,
            response_limit: args.response_limit,
            minimum_response_file_count: args.min_files,
            ..SearchRequest::new(&q)
        };
        let id = client
            .start_search_with_retry(&req, RetryPolicy::default())
            .await
            .with_context(|| format!("start search for '{q}'"))?;

        let mut search = client
            .wait_for_search(id, args.poll_ms)
            .await
            .with_context(|| format!("wait for search '{q}'"))?;
        search.responses = client
            .get_search_responses(id)
            .await
            .with_context(|| format!("responses for search '{q}'"))?;

        let responses = search.response_count;
        let files = search.file_count;

        let fixture = SearchFixture {
            rg_mbid: album.rg_mbid.clone(),
            artist: album.artist.clone(),
            album: album.album.clone(),
            query: q,
            search,
        };

        let json = serde_json::to_string_pretty(&fixture).context("serialize fixture")?;
        std::fs::write(&out_path, &json)
            .with_context(|| format!("write {}", out_path.display()))?;

        println!(
            "  -> {responses} responses, {files} files -> {}",
            out_path.display()
        );
        searched += 1;

        // Respect the search governor (plan §Stage 4: 1 search / 20 s).
        if searched < albums.len() - skipped {
            tokio::time::sleep(Duration::from_millis(args.inter_search_ms)).await;
        }
    }

    println!("Done: {searched} captured, {skipped} skipped");
    Ok(())
}
