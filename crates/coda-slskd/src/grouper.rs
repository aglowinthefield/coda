//! Candidate folder grouping.
//!
//! Groups files from search responses into `(username, folder)` pairs.
//! Splitting on `\` only -- as required by the plan -- is the load-bearing
//! part of this module: Soulseek paths are Windows-style regardless of the
//! sharing peer's OS.  Splitting on `/` would silently mis-group them.
//!
//! Disc subfolders (`Album\CD1`, `Album\Disc 2 - Live`) fold into their
//! parent so a multi-disc release is one candidate, not one per disc.  Only
//! the grouping key changes: every file keeps its original filename verbatim,
//! because enqueueing later needs the exact path the peer shares.

use std::collections::HashMap;

use crate::types::{DirectoryListing, SlskdFile, SlskdSearchResponse};

/// A candidate release: one peer offering one folder worth of audio files.
#[derive(Debug, Clone)]
pub struct CandidateFolder {
    pub username: String,
    /// Windows-style folder path (all but the last `\`-separated component of
    /// any file in this group, minus a trailing disc folder).
    pub folder: String,
    /// Files inside this folder from the search response.
    pub files: Vec<SlskdFile>,
    pub has_free_upload_slot: bool,
    pub upload_speed: i32,
    pub queue_length: i32,
}

/// Derives the parent folder of a Soulseek filename by splitting on `\`.
///
/// `"@@peer\\Music\\Artist\\Album\\01 Track.flac"` → `"@@peer\\Music\\Artist\\Album"`
///
/// Returns the full `filename` unchanged when there is no `\` (i.e. a root-
/// level file with no folder component -- unusual but valid).
pub fn parent_folder(filename: &str) -> &str {
    match filename.rfind('\\') {
        Some(pos) => &filename[..pos],
        None => filename,
    }
}

/// True when one path component names a disc of a multi-disc release:
/// `CD1`, `CD 2`, `Disc 1`, `Disk2`, `DVD1`, optionally followed by a title
/// (`CD1 - Live`).  Roman numerals count too: live peers share `CD I` and
/// `CD II`.  A number must follow the prefix, so `Discography`, `CDs` and
/// `Disc Image` stay ordinary folders.
pub fn is_disc_folder(component: &str) -> bool {
    let lower = component.trim().to_ascii_lowercase();
    let Some(rest) = ["disc", "disk", "dvd", "cd"]
        .iter()
        .find_map(|p| lower.strip_prefix(p))
    else {
        return false;
    };
    let rest = rest.trim_start_matches([' ', '_', '.', '-']);
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let number = if digits > 0 {
        digits
    } else {
        rest.chars()
            .take_while(|c| matches!(c, 'i' | 'v' | 'x'))
            .count()
    };
    // `CD1x` is not a disc folder; `CD1 - Title` and `CD1 (Live)` are.
    number > 0
        && rest[number..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric())
}

/// The folder a file groups under: its parent, or its grandparent when the
/// parent is a disc folder.
fn group_folder(filename: &str) -> &str {
    let folder = parent_folder(filename);
    match folder.rfind('\\') {
        Some(pos) if is_disc_folder(&folder[pos + 1..]) => &folder[..pos],
        _ => folder,
    }
}

type FolderEntry = (Vec<SlskdFile>, bool, i32, i32);

/// Groups all files from `responses` into `(username, folder)` candidates.
///
/// Audio files are identified by extension; the only hard filter here is
/// "folder contains no audio" (see plan §Stage 4) -- a folder with zero audio
/// files is dropped silently.
///
/// Folders come out in order of first appearance in `responses`.  The
/// search pipeline's ranking is a stable sort, so this order breaks score
/// ties; HashMap iteration order made precision@1 vary between runs of the
/// same fixture.
pub fn group_candidates(responses: &[SlskdSearchResponse]) -> Vec<CandidateFolder> {
    // Accumulate files per (username, folder), remembering first appearance.
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    let mut groups: Vec<((String, String), FolderEntry)> = Vec::new();

    for resp in responses {
        for file in &resp.files {
            if !is_audio(&file.filename, file.extension.as_deref()) {
                continue;
            }
            let key = (
                resp.username.clone(),
                group_folder(&file.filename).to_string(),
            );
            let i = *index.entry(key.clone()).or_insert_with(|| {
                groups.push((
                    key,
                    (
                        Vec::new(),
                        resp.has_free_upload_slot,
                        resp.upload_speed,
                        resp.queue_length,
                    ),
                ));
                groups.len() - 1
            });
            groups[i].1.0.push(file.clone());
        }
    }

    groups
        .into_iter()
        .filter(|(_, (files, _, _, _))| !files.is_empty())
        .map(
            |((username, folder), (files, free_slot, speed, queue))| CandidateFolder {
                username,
                folder,
                files,
                has_free_upload_slot: free_slot,
                upload_speed: speed,
                queue_length: queue,
            },
        )
        .collect()
}

/// The folders to list for a candidate: its own, plus each disc subfolder its
/// files came from.  A Soulseek folder listing is not recursive: against live
/// slskd, listing an album folder whose tracks sit in `CD I` and `CD II`
/// returned that one folder with zero files and no subfolders.
pub fn listing_folders(c: &CandidateFolder) -> Vec<String> {
    let mut folders = vec![c.folder.clone()];
    for f in &c.files {
        let parent = parent_folder(&f.filename);
        if !folders.iter().any(|d| d == parent) {
            folders.push(parent.to_string());
        }
    }
    folders
}

/// A candidate's audio files after listing its folders: every listed audio
/// file that groups under the candidate's folder, so a listed `Bonus`
/// subfolder stays out exactly as it does in search grouping.
///
/// Listed filenames are bare (`01 Track.flac`) and carry no attributes (live
/// listings report `attributeCount: 0` and no length), so the full path is
/// rebuilt from the directory name, and a file the search response also
/// returned keeps the search copy with its length, the scorer's strongest
/// evidence.  Search files missing from the listing are kept: they were seen.
pub fn merge_listing(c: &CandidateFolder, listings: &[DirectoryListing]) -> Vec<SlskdFile> {
    let mut files: Vec<SlskdFile> = Vec::new();
    for dir in listings {
        for f in &dir.files {
            let full = if f.filename.contains('\\') {
                f.filename.clone()
            } else {
                format!("{}\\{}", dir.name, f.filename)
            };
            if !is_audio(&full, f.extension.as_deref())
                || group_folder(&full) != c.folder
                || files.iter().any(|x| x.filename == full)
            {
                continue;
            }
            let seen = c.files.iter().find(|s| s.filename == full);
            files.push(seen.cloned().unwrap_or_else(|| SlskdFile {
                filename: full,
                ..f.clone()
            }));
        }
    }
    for s in &c.files {
        if !files.iter().any(|f| f.filename == s.filename) {
            files.push(s.clone());
        }
    }
    files
}

/// Returns true when the filename looks like an audio file.
///
/// Checks the explicit `extension` field first (as reported by slskd), then
/// falls back to the filename suffix.  Filtering is by positive list: anything
/// not on the list is considered non-audio rather than unknown.
pub fn is_audio(filename: &str, extension: Option<&str>) -> bool {
    const AUDIO_EXTENSIONS: &[&str] = &[
        "flac", "mp3", "ogg", "opus", "m4a", "aac", "wav", "alac", "ape", "wv", "aiff", "dsf",
        "dff",
    ];

    let ext = extension.filter(|e| !e.is_empty()).unwrap_or_else(|| {
        // Derive from filename suffix.
        filename.rsplit_once('.').map(|(_, e)| e).unwrap_or("")
    });

    AUDIO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_folder_splits_on_backslash() {
        assert_eq!(
            parent_folder(r"@@peer\Music\Artist\Album\01 Track.flac"),
            r"@@peer\Music\Artist\Album"
        );
    }

    #[test]
    fn parent_folder_no_backslash_returns_filename() {
        assert_eq!(parent_folder("bare.flac"), "bare.flac");
    }

    #[test]
    fn slash_is_not_a_separator() {
        // macOS peers send Windows paths; a '/' is part of the filename, not a
        // separator.  This test ensures we never split on '/'.
        let path = r"@@mac\Music/Library\Artist\Album\01.flac";
        let parent = parent_folder(path);
        assert_eq!(parent, r"@@mac\Music/Library\Artist\Album");
    }

    #[test]
    fn group_candidates_drops_non_audio() {
        use crate::types::FileAttribute;

        let resp = SlskdSearchResponse {
            username: "peer".into(),
            token: 1,
            has_free_upload_slot: true,
            upload_speed: 100_000,
            queue_length: 0,
            file_count: 2,
            locked_file_count: 0,
            files: vec![
                SlskdFile {
                    code: 1,
                    filename: r"@@peer\Music\Album\01.flac".into(),
                    size: 30_000_000,
                    extension: Some("flac".into()),
                    attribute_count: 0,
                    attributes: vec![],
                    bit_rate: None,
                    length: Some(180),
                    is_variable_bit_rate: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                },
                SlskdFile {
                    code: 2,
                    filename: r"@@peer\Music\Album\cover.jpg".into(),
                    size: 120_000,
                    extension: Some("jpg".into()),
                    attribute_count: 0,
                    attributes: vec![],
                    bit_rate: None,
                    length: None,
                    is_variable_bit_rate: None,
                    sample_rate: None,
                    bit_depth: None,
                },
            ],
            locked_files: vec![],
        };
        let _ = FileAttribute {
            attr_type: 0,
            value: 0,
        }; // compile check

        let candidates = group_candidates(&[resp]);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].files.len(), 1, "jpg must be dropped");
        assert_eq!(
            candidates[0].files[0].filename,
            r"@@peer\Music\Album\01.flac"
        );
    }

    #[test]
    fn group_candidates_separates_peers() {
        let make_resp = |username: &str, folder: &str| SlskdSearchResponse {
            username: username.into(),
            token: 1,
            has_free_upload_slot: true,
            upload_speed: 100_000,
            queue_length: 0,
            file_count: 1,
            locked_file_count: 0,
            files: vec![SlskdFile {
                code: 1,
                filename: format!(r"@@{username}\{folder}\01.flac"),
                size: 30_000_000,
                extension: Some("flac".into()),
                attribute_count: 0,
                attributes: vec![],
                bit_rate: None,
                length: Some(200),
                is_variable_bit_rate: None,
                sample_rate: Some(44100),
                bit_depth: Some(16),
            }],
            locked_files: vec![],
        };

        let responses = vec![
            make_resp("alice", r"Music\Album"),
            make_resp("bob", r"Music\Album"),
        ];
        let candidates = group_candidates(&responses);
        assert_eq!(candidates.len(), 2, "alice and bob are separate candidates");

        // Response order, every time: the ranking's stable sort leans on it
        // to break score ties.  A HashMap order flipped these between runs.
        let many: Vec<_> = (0..20)
            .map(|i| make_resp(&format!("peer{i:02}"), r"Music\Album"))
            .collect();
        for _ in 0..5 {
            let names: Vec<_> = group_candidates(&many)
                .into_iter()
                .map(|c| c.username)
                .collect();
            let want: Vec<_> = (0..20).map(|i| format!("peer{i:02}")).collect();
            assert_eq!(names, want);
        }
    }

    fn flac(filename: &str) -> SlskdFile {
        SlskdFile {
            code: 1,
            filename: filename.into(),
            size: 1,
            extension: Some("flac".into()),
            attribute_count: 0,
            attributes: vec![],
            bit_rate: None,
            length: Some(200),
            is_variable_bit_rate: None,
            sample_rate: None,
            bit_depth: None,
        }
    }

    fn response(files: &[&str]) -> SlskdSearchResponse {
        SlskdSearchResponse {
            username: "peer".into(),
            token: 1,
            has_free_upload_slot: true,
            upload_speed: 1,
            queue_length: 0,
            file_count: files.len() as i32,
            locked_file_count: 0,
            files: files.iter().map(|f| flac(f)).collect(),
            locked_files: vec![],
        }
    }

    fn sorted(mut c: Vec<CandidateFolder>) -> Vec<(String, Vec<String>)> {
        c.sort_by(|a, b| a.folder.cmp(&b.folder));
        c.into_iter()
            .map(|c| {
                let mut f: Vec<_> = c.files.into_iter().map(|f| f.filename).collect();
                f.sort();
                (c.folder, f)
            })
            .collect()
    }

    #[test]
    fn disc_folder_names() {
        for yes in [
            "CD1",
            "cd 2",
            "Disc 1",
            "DISK2",
            "DVD1",
            "CD1 - Title",
            "Disc 2 (Live)",
            "CD_3",
        ] {
            assert!(is_disc_folder(yes), "{yes}");
        }
        for no in [
            "Bonus",
            "Discography",
            "CDs",
            "CD",
            "Disc One",
            "CD1x",
            "Album",
        ] {
            assert!(!is_disc_folder(no), "{no}");
        }
    }

    #[test]
    fn disc_subfolders_merge_under_parent_with_filenames_verbatim() {
        let got = sorted(group_candidates(&[response(&[
            r"@@peer\Music\Album\CD1\01 A.flac",
            r"@@peer\Music\Album\CD 2 - Live\01 B.flac",
            r"@@peer\Music\Album\Disc 3\01 C.flac",
        ])]));
        assert_eq!(
            got,
            vec![(
                r"@@peer\Music\Album".to_string(),
                vec![
                    r"@@peer\Music\Album\CD 2 - Live\01 B.flac".to_string(),
                    r"@@peer\Music\Album\CD1\01 A.flac".to_string(),
                    r"@@peer\Music\Album\Disc 3\01 C.flac".to_string(),
                ]
            )]
        );
    }

    #[test]
    fn bonus_subfolder_is_not_merged() {
        let got = sorted(group_candidates(&[response(&[
            r"@@peer\Music\Album\01 A.flac",
            r"@@peer\Music\Album\Bonus\01 B.flac",
        ])]));
        assert_eq!(
            got,
            vec![
                (
                    r"@@peer\Music\Album".to_string(),
                    vec![r"@@peer\Music\Album\01 A.flac".to_string()]
                ),
                (
                    r"@@peer\Music\Album\Bonus".to_string(),
                    vec![r"@@peer\Music\Album\Bonus\01 B.flac".to_string()]
                ),
            ]
        );
    }

    #[test]
    fn listing_merges_disc_folders_and_keeps_search_lengths() {
        let c = &group_candidates(&[response(&[
            r"@@peer\Album\CD I\01 A.flac",
            r"@@peer\Album\CD II\01 B.flac",
        ])])[0];
        let mut folders = listing_folders(c);
        folders[1..].sort();
        assert_eq!(
            folders,
            [r"@@peer\Album", r"@@peer\Album\CD I", r"@@peer\Album\CD II"]
        );
        // As live listings send them: bare name, empty extension, no length.
        let bare = |name: &str| SlskdFile {
            length: None,
            extension: Some(String::new()),
            ..flac(name)
        };
        let listings = [
            DirectoryListing {
                name: r"@@peer\Album".into(),
                file_count: 1,
                files: vec![bare("cover.jpg")],
            },
            DirectoryListing {
                name: r"@@peer\Album\CD I".into(),
                file_count: 2,
                files: vec![bare("01 A.flac"), bare("02 C.flac")],
            },
            DirectoryListing {
                name: r"@@peer\Album\Bonus".into(),
                file_count: 1,
                files: vec![bare("01 X.flac")],
            },
        ];
        let got: Vec<_> = merge_listing(c, &listings)
            .into_iter()
            .map(|f| (f.filename, f.length))
            .collect();
        assert_eq!(
            got,
            [
                // Seen in the search: keeps its length.
                (r"@@peer\Album\CD I\01 A.flac".to_string(), Some(200)),
                // Only in the listing: full path rebuilt, no length.
                (r"@@peer\Album\CD I\02 C.flac".to_string(), None),
                // Not listed here, but seen in the search: kept.
                (r"@@peer\Album\CD II\01 B.flac".to_string(), Some(200)),
            ]
        );
    }
}
