//! The search escalation ladder (plan §Stage 4): up to four Soulseek queries
//! for one release group, tried in order and escalated only on empty results.
//!
//! Text is passed through as MB spells it. Folding 深草彰 or "Sigur Rós" to
//! ASCII would search for something no peer named their folder; romanisation
//! comes from MB's own aliases (step 4), never from transliteration.

use crate::{ArtistAlias, MatchSubject};

/// Search texts for `subject`, most specific first, deduplicated.
///
/// Empty when the title is empty or all brackets ("[Untitled]"): every step
/// would then be the artist alone, which spends a governor token on 250
/// responses of the whole discography.
pub fn search_ladder(subject: &MatchSubject) -> Vec<String> {
    let artist = &subject.artist_credit;
    let album = &subject.title;
    let stripped = clean(&strip_brackets(album));
    if stripped.is_empty() {
        return Vec::new();
    }
    let mut steps = vec![format!("{artist} {album}"), format!("{artist} {stripped}")];
    // Words are counted without brackets: "Amnesiac (Remastered)" is the
    // single word the plan skips, not two.
    if stripped.split(' ').count() > 1 {
        steps.push(album.clone());
    }
    // Stripped: when step 4 runs, steps 1-2 found nothing, and the step-2
    // evidence is that brackets do not help.
    if !is_latin(artist)
        && let Some(alias) = romanised_alias(subject)
    {
        steps.push(format!("{} {stripped}", alias.name));
    }

    let mut out: Vec<String> = Vec::new();
    for s in steps.iter().map(|s| clean(s)) {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Fewest tracks on any release in the group: slskd's
/// `minimumResponseFileCount`, so the server drops single-track noise.
pub fn min_track_count(subject: &MatchSubject) -> Option<u32> {
    track_counts(subject).min()
}

/// Most tracks on any release in the group; with [`min_track_count`], the
/// scorer's acceptable track-count range.
pub fn max_track_count(subject: &MatchSubject) -> Option<u32> {
    track_counts(subject).max()
}

// Releases with no tracklist entered are skipped: a 0 would make the minimum
// meaningless rather than permissive.
fn track_counts(subject: &MatchSubject) -> impl Iterator<Item = u32> + '_ {
    subject
        .releases
        .iter()
        .map(|r| r.media.iter().map(Vec::len).sum::<usize>() as u32)
        .filter(|&n| n > 0)
}

/// Soulseek splits search text into words and treats a leading `-` as
/// "exclude this word", so "Artist - Album" would exclude nothing useful and
/// "-ism" would exclude results. Strip leading dashes; collapse whitespace.
fn clean(s: &str) -> String {
    s.split_whitespace()
        .map(|w| w.trim_start_matches('-'))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Drop bracketed qualifiers -- "(Deluxe Edition)", "[Remastered]" -- which
/// peers' folder names routinely omit.
fn strip_brackets(s: &str) -> String {
    let mut depth = 0usize;
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '(' | '[' | '{' | '（' | '【' => depth += 1,
            ')' | ']' | '}' | '）' | '】' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Every letter is Latin script: Basic Latin through Latin Extended-B, plus
/// Latin Extended Additional (Vietnamese). "Ryūichi Sakamoto" is Latin;
/// "深草彰" and "Sigur Rós & 王菲" are not. No letters at all is not Latin.
fn is_latin(s: &str) -> bool {
    let mut letters = s.chars().filter(|c| c.is_alphabetic()).peekable();
    letters.peek().is_some()
        && letters.all(|c| (c as u32) < 0x250 || ('\u{1E00}'..='\u{1EFF}').contains(&c))
}

/// The best Latin-script alias of the lead artist, falling back to later
/// credited artists. A locale-primary English or `*_Latn` alias is the
/// romanisation MB editors chose; any other Latin alias is a weaker guess.
fn romanised_alias(subject: &MatchSubject) -> Option<&ArtistAlias> {
    let rank = |a: &ArtistAlias| {
        let loc = a.locale.as_deref().unwrap_or("");
        let romanised = loc.starts_with("en") || loc.contains("Latn");
        match (a.primary_for_locale, romanised) {
            (true, true) => 0,
            (false, true) => 1,
            _ => 2,
        }
    };
    subject.artist_mbids.iter().find_map(|artist| {
        subject
            .aliases
            .iter()
            .filter(|a| a.artist_mbid == *artist && is_latin(&a.name))
            .min_by_key(|a| rank(a))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReleaseTracklist;
    use uuid::Uuid;

    const ARTIST: Uuid = Uuid::from_u128(1);

    fn subject(artist: &str, album: &str) -> MatchSubject {
        MatchSubject {
            rg_mbid: Uuid::from_u128(9),
            title: album.into(),
            artist_credit: artist.into(),
            artist_mbids: vec![ARTIST],
            aliases: Vec::new(),
            releases: Vec::new(),
        }
    }

    fn alias(name: &str, locale: Option<&str>, primary: bool) -> ArtistAlias {
        ArtistAlias {
            artist_mbid: ARTIST,
            name: name.into(),
            sort_name: name.into(),
            locale: locale.map(str::to_string),
            primary_for_locale: primary,
            alias_type: Some("Artist name".into()),
        }
    }

    fn release(media: Vec<usize>) -> ReleaseTracklist {
        ReleaseTracklist {
            release_mbid: Uuid::from_u128(media.len() as u128),
            title: "x".into(),
            status: Some("Official".into()),
            country: None,
            date: None,
            formats: vec!["CD".into(); media.len()],
            media: media.into_iter().map(|n| vec![Some(1000); n]).collect(),
        }
    }

    #[test]
    fn cjk_artist_gets_a_romanised_step() {
        let mut s = subject("深草彰", "Ver Mais Longe");
        s.aliases = vec![
            alias("深草 彰", Some("ja"), true),
            alias("Fukakusa Akio", None, false),
            alias("Akio Fukakusa", Some("en"), true),
        ];
        assert_eq!(
            search_ladder(&s),
            [
                "深草彰 Ver Mais Longe",
                "Ver Mais Longe",
                "Akio Fukakusa Ver Mais Longe",
            ]
        );
    }

    #[test]
    fn latin_artist_never_uses_an_alias() {
        let mut s = subject("Faye Wong", "Fable");
        s.aliases = vec![alias("Wang Fei", Some("en"), true)];
        assert_eq!(search_ladder(&s), ["Faye Wong Fable"]);
    }

    #[test]
    fn cjk_artist_without_latin_alias_has_no_step_four() {
        let mut s = subject("王菲", "寓言");
        s.aliases = vec![alias("王靖雯", Some("zh"), false)];
        assert_eq!(search_ladder(&s), ["王菲 寓言"]);
    }

    #[test]
    fn single_word_album_skips_album_alone() {
        assert_eq!(
            search_ladder(&subject("Radiohead", "Kid A")),
            ["Radiohead Kid A", "Kid A"]
        );
        assert_eq!(
            search_ladder(&subject("Radiohead", "Amnesiac")),
            ["Radiohead Amnesiac"]
        );
    }

    #[test]
    fn bracketed_qualifiers_are_stripped_in_step_two() {
        assert_eq!(
            search_ladder(&subject("Björk", "Post (Deluxe Edition) [Remastered]")),
            ["Björk Post (Deluxe Edition) [Remastered]", "Björk Post"],
            "one word once stripped, so no album-alone step"
        );
        assert_eq!(
            search_ladder(&subject("Radiohead", "Kid A (Remastered)")),
            [
                "Radiohead Kid A (Remastered)",
                "Radiohead Kid A",
                "Kid A (Remastered)",
            ]
        );
    }

    #[test]
    fn all_bracket_title_never_searches_the_artist_alone() {
        for title in ["", "(untitled)", "[Untitled] (Live)", "  - "] {
            assert_eq!(
                search_ladder(&subject("Radiohead", title)),
                [""; 0],
                "{title:?}"
            );
        }
    }

    #[test]
    fn romanised_step_uses_the_stripped_album() {
        let mut s = subject("王菲", "寓言 (Remastered)");
        s.aliases = vec![alias("Faye Wong", Some("en"), true)];
        assert_eq!(
            search_ladder(&s),
            ["王菲 寓言 (Remastered)", "王菲 寓言", "Faye Wong 寓言"]
        );
    }

    #[test]
    fn leading_dashes_would_exclude_words() {
        assert_eq!(
            search_ladder(&subject("-ism", "Live - At  -Home")),
            ["ism Live At Home", "Live At Home"]
        );
    }

    #[test]
    fn track_counts_span_releases_and_all_media() {
        let mut s = subject("a", "b");
        assert_eq!(min_track_count(&s), None);
        s.releases = vec![release(vec![12]), release(vec![12, 8]), release(vec![])];
        assert_eq!(min_track_count(&s), Some(12));
        assert_eq!(max_track_count(&s), Some(20));
    }
}
