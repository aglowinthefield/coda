//! Soulseek path utilities.
//!
//! Soulseek peers send Windows-style, backslash-separated paths such as
//! `@@klokp\Artists\P\Pepo Galán\01 song.flac`. This module never normalises
//! those bytes: paths from `localDirectoryName` in slskd events must reach the
//! betanin POST unchanged, including NFD filenames from macOS peers.

/// Extract the parent folder from a Soulseek path by splitting on `\` only.
///
/// Splitting on `/` instead would silently mis-group paths, because Soulseek
/// paths use Windows separators regardless of the peer's OS.
///
/// ```
/// # use coda_core::path::soulseek_parent;
/// assert_eq!(
///     soulseek_parent(r"@@klokp\Albums\Pepo Galán\01 song.flac"),
///     r"@@klokp\Albums\Pepo Galán",
/// );
/// assert_eq!(soulseek_parent("bare_file.mp3"), "");
/// ```
pub fn soulseek_parent(path: &str) -> &str {
    match path.rfind('\\') {
        Some(pos) => &path[..pos],
        None => "",
    }
}

/// The grouping key for a Soulseek search result.
///
/// Every file with the same `(username, parent_folder)` pair belongs to one
/// candidate release folder. One candidate = one potential release.
pub fn group_key<'a>(username: &'a str, path: &'a str) -> (&'a str, &'a str) {
    (username, soulseek_parent(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_strips_filename() {
        assert_eq!(
            soulseek_parent(r"@@klokp\Albums\Pepo Galán\01 song.flac"),
            r"@@klokp\Albums\Pepo Galán",
        );
    }

    #[test]
    fn bare_filename_gives_empty_parent() {
        assert_eq!(soulseek_parent("file.mp3"), "");
    }

    #[test]
    fn forward_slash_is_not_a_separator() {
        // A path that uses '/' instead of '\' is treated as a bare filename.
        // Splitting on '/' would silently mis-group Soulseek peers.
        assert_eq!(soulseek_parent("Albums/Pepo Galán/file.mp3"), "");
    }

    #[test]
    fn nfd_filename_is_preserved_verbatim() {
        // U+0301 (combining acute accent) makes "Galán" NFD. The parent must
        // contain the same bytes without any normalisation.
        let nfd = "@@peer\\\u{0047}\u{0061}\u{006C}\u{0061}\u{0301}\u{006E}\\file.flac";
        let parent = soulseek_parent(nfd);
        assert!(
            nfd.starts_with(parent),
            "parent should be a byte-identical prefix of the input path"
        );
        assert!(parent.contains('\u{0301}'), "combining acute must survive");
    }

    #[test]
    fn same_folder_different_users_produce_different_keys() {
        let path = r"Albums\Pepo Galán\file.flac";
        assert_ne!(group_key("alice", path), group_key("bob", path));
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// `soulseek_parent` returns a verbatim byte prefix of the input.
        /// No normalisation, no re-encoding -- paths reach betanin unchanged.
        #[test]
        fn parent_is_verbatim_prefix(path in "\\PC*") {
            let parent = soulseek_parent(&path);
            prop_assert!(
                path.starts_with(parent),
                "parent {:?} is not a byte-identical prefix of {:?}",
                parent,
                path,
            );
        }

        /// Two paths with the same content but different usernames always
        /// land in separate groups. A peer boundary is always a group boundary.
        #[test]
        fn distinct_users_never_share_a_group(
            user_a in "[a-z]{1,20}",
            user_b in "[a-z]{1,20}",
            path in "\\PC*",
        ) {
            prop_assume!(user_a != user_b);
            prop_assert_ne!(group_key(&user_a, &path), group_key(&user_b, &path));
        }

        /// Two paths in distinct parent folders always produce distinct group
        /// keys, even when the username and the filename are identical.
        #[test]
        fn distinct_parents_produce_distinct_groups(
            user  in "[a-z]{1,20}",
            dir_a in "[a-z]{1,10}",
            dir_b in "[a-z]{1,10}",
            file  in "[a-z]{1,10}\\.flac",
        ) {
            prop_assume!(dir_a != dir_b);
            // Construct two paths that differ only in the parent directory.
            let path_a = format!("@@peer\\{}\\{}", dir_a, file);
            let path_b = format!("@@peer\\{}\\{}", dir_b, file);
            prop_assert_ne!(
                group_key(&user, &path_a),
                group_key(&user, &path_b),
            );
        }
    }
}
