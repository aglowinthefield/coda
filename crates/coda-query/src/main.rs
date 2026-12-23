//! Ask a watch what it would want, and cross-check against what beets holds.
//!
//! This is M1's whole deliverable: it answers a question the current setup
//! cannot answer at all -- "what has this label released that I do not own?" --
//! with no UI, no slskd and no downloads.
//!
//!     coda-query label --mbid 74a634d2-6de7-4809-8ee2-459b7c61e23f --not-owned
//!     coda-query watches --not-owned

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use coda_beets::BeetsLibrary;
use coda_core::{Store, WantedSource, WatchKind};
use coda_mb::{MbReplica, ReleaseGroupRef, TypeFilter};
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "coda-query", about = "Query the local MusicBrainz replica")]
struct Cli {
    /// Postgres URL for the MusicBrainz replica.
    #[arg(long, env = "CODA_MB_URL")]
    mb_url: Option<String>,

    /// beets library.db. Ownership is always read from beets, never cached.
    #[arg(long, env = "CODA_BEETS_DB")]
    beets_db: Option<PathBuf>,

    /// coda's own state. Created and migrated on first use.
    #[arg(long, env = "CODA_DB", default_value = "coda.db")]
    db: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Release groups issued by a label.
    Label {
        #[arg(long)]
        mbid: Uuid,
        /// Hide anything already in the beets library.
        #[arg(long)]
        not_owned: bool,
    },
    /// Release groups in a MusicBrainz series.
    Series {
        #[arg(long)]
        mbid: Uuid,
        #[arg(long)]
        not_owned: bool,
    },
    /// One-time import of watches and the Lidarr wanted list into coda.db.
    ///
    /// Idempotent: watches upsert on (kind, mbid), and wanted items are added
    /// only if absent, so re-running never resets an item already in flight.
    /// After this, lidarr.db is never read again -- coda has no Lidarr
    /// compatibility layer.
    Seed {
        #[arg(long, default_value = "data/watch-seeds.tsv")]
        watches: PathBuf,
        #[arg(long, default_value = "data/seed-wanted.tsv")]
        wanted: PathBuf,
    },
    /// Run every watch in the seeds file.
    ///
    /// Always lists what is wanted rather than what is held -- that is the
    /// question this command exists to answer -- so there is no --not-owned
    /// flag here. Use --summary for totals only.
    Watches {
        #[arg(long, default_value = "data/watch-seeds.tsv")]
        seeds: PathBuf,
        /// Per-watch totals only.
        #[arg(long)]
        summary: bool,
    },
}

/// One line of `data/watch-seeds.tsv`.
struct Seed {
    kind: String,
    mbid: Uuid,
    name: String,
    filter: TypeFilter,
}

fn parse_seeds(path: &PathBuf) -> Result<Vec<Seed>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading seeds from {}", path.display()))?;
    let mut seeds = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 3 {
            continue;
        }
        let ints = |s: Option<&&str>| -> Vec<i32> {
            s.map(|v| {
                v.split(',')
                    .filter_map(|x| x.trim().parse::<i32>().ok())
                    .collect()
            })
            .unwrap_or_default()
        };
        // Columns 4 and 5 are the FORK's enum integers, not MusicBrainz ids.
        let primary = ints(f.get(3));
        let excluded = ints(f.get(4));
        let filter = if primary.is_empty() {
            TypeFilter::default()
        } else {
            TypeFilter::from_fork_enums(&primary, &excluded)
        };
        seeds.push(Seed {
            kind: f[0].to_string(),
            mbid: Uuid::parse_str(f[1])
                .with_context(|| format!("bad mbid for watch '{}'", f[2]))?,
            name: f[2].to_string(),
            filter,
        });
    }
    Ok(seeds)
}

/// Is this release group already in the library?
///
/// Tries the release-group id first, which costs no extra query and catches the
/// overwhelming majority (beets has an MBID on 20,413 of 20,516 albums). Only on
/// a miss does it pay for the release list, because beets stores the MB *release*
/// id in `mb_albumid` and a group can be owned under a release we did not match.
async fn is_owned(beets: &BeetsLibrary, mb: &MbReplica, rg: &ReleaseGroupRef) -> Result<bool> {
    let mbid = rg.mbid.to_string();
    if beets.owns_release_group(&mbid, &[]).await?.is_some() {
        return Ok(true);
    }
    let releases = mb.release_mbids(rg.mbid).await?;
    Ok(beets.owns_release_group(&mbid, &releases).await?.is_some())
}

fn default_mb_url() -> String {
    let pass = std::env::var("CODA_DBPASS").unwrap_or_default();
    format!("postgres://coda:{pass}@mb-mirror:5432/musicbrainz_db")
}

fn default_beets_db() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/beets/library.db")
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    // Before parsing: clap reads CODA_* from the environment.
    dotenvy::dotenv().ok();
    let cli = Cli::parse();
    let mb_url = cli.mb_url.clone().unwrap_or_else(default_mb_url);
    let mb = MbReplica::connect_within(&mb_url, std::time::Duration::from_secs(5))
        .await
        .context(
            "connecting to the MusicBrainz replica (is mb-mirror reachable over Tailscale?)",
        )?;
    let beets = BeetsLibrary::open(cli.beets_db.clone().unwrap_or_else(default_beets_db))
        .await
        .context("opening the beets library")?;

    match &cli.command {
        Command::Label { mbid, not_owned } => {
            let groups = mb
                .label_release_groups(*mbid, &TypeFilter::default())
                .await?;
            report(&beets, &mb, &groups, *not_owned).await?;
        }
        Command::Series { mbid, not_owned } => {
            let groups = mb.series_release_groups(*mbid).await?;
            report(&beets, &mb, &groups, *not_owned).await?;
        }
        Command::Seed { watches, wanted } => {
            let store = Store::open(&cli.db).await.context("opening coda.db")?;

            let seeds = parse_seeds(watches)?;
            let mut n_watches = 0usize;
            for s in &seeds {
                let Some(kind) = WatchKind::parse(&s.kind) else {
                    eprintln!("skipping unknown watch kind '{}' for {}", s.kind, s.name);
                    continue;
                };
                // Store MusicBrainz type NAMES, not the fork's enum integers.
                // coda has no reason to carry Lidarr's encoding forward, and
                // names are what the queries actually match on.
                //
                // Series watches get no filters at all: MusicBrainzSeriesSettings
                // carries only a series id, and series_release_groups applies no
                // type filtering, so writing defaults here would advertise
                // filtering that never happens.
                let filters = if kind == WatchKind::Series {
                    "{}".to_string()
                } else {
                    serde_json::json!({
                        "primary": s.filter.primary,
                        "excluded_secondary": s.filter.excluded_secondary,
                        "official_only": s.filter.official_only,
                        "exclude_various_artists": s.filter.exclude_various_artists,
                    })
                    .to_string()
                };
                store
                    .upsert_watch(kind, &s.mbid.to_string(), &s.name, &filters)
                    .await?;
                n_watches += 1;
            }

            // Ownership-checked on the way in, so anything beets already holds
            // never enters the list. Measured beforehand: only ~14 of the 2,219
            // are owned, so this is cheap insurance rather than the main event.
            let text = std::fs::read_to_string(wanted)
                .with_context(|| format!("reading {}", wanted.display()))?;
            let (mut added, mut already_owned, mut already_tracked) = (0usize, 0usize, 0usize);
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mbid = line.split('\t').next().unwrap_or_default();
                if Uuid::parse_str(mbid).is_err() {
                    continue;
                }
                if beets.owns_release_group(mbid, &[]).await?.is_some() {
                    already_owned += 1;
                } else if store.add_wanted(mbid, WantedSource::Seed, None).await? {
                    added += 1;
                } else {
                    already_tracked += 1;
                }
            }

            println!("seeded {n_watches} watches");
            println!(
                "wanted: {added} added, {already_owned} already owned, {already_tracked} already tracked"
            );
            for (state, n) in store.count_wanted_by_state().await? {
                println!("  {state:<12} {n}");
            }
        }
        Command::Watches { seeds, summary } => {
            let seeds = parse_seeds(seeds)?;
            let (mut t_total, mut t_owned) = (0usize, 0usize);
            for seed in &seeds {
                let groups = match seed.kind.as_str() {
                    "label" => mb.label_release_groups(seed.mbid, &seed.filter).await?,
                    "series" => mb.series_release_groups(seed.mbid).await?,
                    other => {
                        eprintln!("skipping unknown watch kind '{other}' for {}", seed.name);
                        continue;
                    }
                };
                let mut owned = 0usize;
                let mut missing = Vec::new();
                for g in &groups {
                    if is_owned(&beets, &mb, g).await? {
                        owned += 1;
                    } else {
                        missing.push(g);
                    }
                }
                t_total += groups.len();
                t_owned += owned;
                println!(
                    "{:<28} {:>4} releases  {:>4} owned  {:>4} wanted",
                    seed.name,
                    groups.len(),
                    owned,
                    groups.len() - owned
                );
                if !summary {
                    for g in missing {
                        println!("    {}", fmt_group(g));
                    }
                }
            }
            println!(
                "\n{} watches: {} releases, {} owned, {} wanted",
                seeds.len(),
                t_total,
                t_owned,
                t_total - t_owned
            );
        }
    }
    Ok(())
}

async fn report(
    beets: &BeetsLibrary,
    mb: &MbReplica,
    groups: &[ReleaseGroupRef],
    not_owned: bool,
) -> Result<()> {
    let mut owned = 0usize;
    for g in groups {
        let is_o = is_owned(beets, mb, g).await?;
        if is_o {
            owned += 1;
        }
        if not_owned && is_o {
            continue;
        }
        let mark = if is_o { "have" } else { "want" };
        println!("{mark}  {}", fmt_group(g));
    }
    println!(
        "\n{} releases, {} owned, {} wanted",
        groups.len(),
        owned,
        groups.len() - owned
    );
    Ok(())
}

fn fmt_group(g: &ReleaseGroupRef) -> String {
    let year = g
        .first_year
        .map(|y| y.to_string())
        .unwrap_or_else(|| "----".into());
    let ty = g.primary_type.as_deref().unwrap_or("?");
    format!("[{year}] {} - {} ({ty})", g.artist, g.title)
}
