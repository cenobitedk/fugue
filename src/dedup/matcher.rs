use std::collections::HashMap;

use sqlx::SqlitePool;
use tracing::debug;

use crate::error::FugueError;
use crate::id::encode_dedup_id;

/// A member of a dedup group.
pub struct DedupMember {
    pub namespaced_id: String,
    pub backend_idx: usize,
    pub bitrate: Option<i64>,
    pub format: Option<String>,
}

/// Normalize a string for fingerprinting: lowercase, trim, collapse whitespace,
/// strip common noise like "(Remastered)", "[Deluxe Edition]", etc.
pub fn normalize(s: &str) -> String {
    let s = s.to_lowercase();
    // Strip common suffixes in parentheses/brackets
    let s = regex_lite_strip(&s);
    // Collapse whitespace
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

/// Simple bracket/paren stripping without pulling in regex crate.
fn regex_lite_strip(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut depth_paren = 0i32;
    let mut depth_bracket = 0i32;
    for c in s.chars() {
        match c {
            '(' => depth_paren += 1,
            ')' => {
                depth_paren = (depth_paren - 1).max(0);
                continue;
            }
            '[' => depth_bracket += 1,
            ']' => {
                depth_bracket = (depth_bracket - 1).max(0);
                continue;
            }
            _ if depth_paren > 0 || depth_bracket > 0 => continue,
            _ => result.push(c),
        }
    }
    result
}

/// Key for deciding that two artist strings are the same person or group.
///
/// Jellyfin and Bandcamp disagree on accents, apostrophes, "&" versus "and",
/// a leading "The", and "Beatles, The". Album and track fingerprints use this
/// for the artist part so those copies land in one group.
pub fn artist_key(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '&' => folded.push_str(" and "),
            '\'' | '’' | '‘' | '`' | '´' | 'ʼ' => {}
            'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' | 'ā' | 'ă' | 'ą' | 'Á' | 'À' | 'Ä' | 'Â' | 'Ã'
            | 'Å' | 'Ā' => folded.push('a'),
            'æ' | 'Æ' => folded.push_str("ae"),
            'ç' | 'ć' | 'č' | 'Ç' | 'Ć' | 'Č' => folded.push('c'),
            'đ' | 'ð' | 'Đ' | 'Ð' => folded.push('d'),
            'é' | 'è' | 'ë' | 'ê' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'É' | 'È' | 'Ë' | 'Ê' | 'Ē' => {
                folded.push('e')
            }
            'í' | 'ì' | 'ï' | 'î' | 'ī' | 'ĭ' | 'į' | 'Í' | 'Ì' | 'Ï' | 'Î' => {
                folded.push('i')
            }
            'ł' | 'ľ' | 'ĺ' | 'Ł' => folded.push('l'),
            'ñ' | 'ń' | 'ň' | 'Ñ' | 'Ń' => folded.push('n'),
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'ō' | 'ő' | 'ø' | 'Ó' | 'Ò' | 'Ö' | 'Ô' | 'Õ' | 'Ø' => {
                folded.push('o')
            }
            'œ' | 'Œ' => folded.push_str("oe"),
            'ř' | 'ŕ' | 'Ř' => folded.push('r'),
            'ś' | 'š' | 'ş' | 'Ś' | 'Š' => folded.push('s'),
            'ß' => folded.push_str("ss"),
            'ť' | 'ţ' | 'Ť' => folded.push('t'),
            'ú' | 'ù' | 'ü' | 'û' | 'ū' | 'ů' | 'ű' | 'Ú' | 'Ù' | 'Ü' | 'Û' => {
                folded.push('u')
            }
            'ý' | 'ÿ' | 'Ý' => folded.push('y'),
            'ž' | 'ź' | 'ż' | 'Ž' => folded.push('z'),
            _ => folded.push(c),
        }
    }
    let loose = normalize(&folded);
    let spaced: String = loose
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    let collapsed = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    // "Artist feat. Guest" and "Artist" are the same library entry. One
    // backend stores the album artist, the other the track credit.
    let unfeatured = strip_featured_credit(&collapsed);
    let without_the = strip_leading_the(&unfeatured);
    let compact: String = without_the
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if compact.is_empty() {
        format!("raw:{}", name.trim().to_lowercase())
    } else {
        compact
    }
}

fn strip_leading_the(name: &str) -> &str {
    name.strip_prefix("the ")
        .or_else(|| name.strip_suffix(" the"))
        .unwrap_or(name)
        .trim()
}

/// Drop a trailing featured-artist credit. The marker has to be its own word,
/// so "Sleeping With Sirens" and "Feat of Strength" stay intact.
fn strip_featured_credit(name: &str) -> String {
    const MARKERS: &[&str] = &[" featuring ", " feat ", " ft "];
    let mut end = name.len();
    for marker in MARKERS {
        if let Some(idx) = name.find(marker) {
            if idx > 0 && idx < end {
                end = idx;
            }
        }
    }
    name[..end].trim().to_string()
}

/// Which of two labels should represent one folded artist.
/// More albums wins. A tie keeps the longer spelling, so "Sigur Rós" beats
/// "Sigur Ros" and the artist index matches album credits.
pub fn prefer_artist_label(new_count: i64, new_name: &str, old_count: i64, old_name: &str) -> bool {
    new_count > old_count
        || (new_count == old_count && new_name.chars().count() > old_name.chars().count())
}

/// Generate a track fingerprint: "artist::album::title::track_number"
pub fn track_fingerprint(
    artist: &str,
    album: &str,
    title: &str,
    track_number: Option<i64>,
) -> String {
    let track_str = track_number.map(|n| n.to_string()).unwrap_or_default();
    format!(
        "t::{}::{}::{}::{}",
        artist_key(artist),
        normalize(album),
        normalize(title),
        track_str
    )
}

/// Generate an album fingerprint: "artist::album"
pub fn album_fingerprint(artist: &str, album: &str) -> String {
    format!("a::{}::{}", artist_key(artist), normalize(album))
}

/// Find duplicate tracks by grouping on normalized fingerprint.
pub async fn find_duplicate_tracks(
    db: &SqlitePool,
) -> Result<HashMap<String, Vec<DedupMember>>, FugueError> {
    let rows: Vec<(String, String, i64, String, Option<String>, Option<i64>, Option<i64>, Option<String>)> =
        sqlx::query_as(
            "SELECT id, COALESCE(artist, ''), backend_idx, COALESCE(album, ''), title, track_number, bitrate, suffix FROM tracks",
        )
        .fetch_all(db)
        .await?;

    let mut groups: HashMap<String, Vec<DedupMember>> = HashMap::new();

    for (namespaced_id, artist, backend_idx, album, title, track_number, bitrate, suffix) in rows {
        let title = title.unwrap_or_default();
        let fp = track_fingerprint(&artist, &album, &title, track_number);
        groups.entry(fp).or_default().push(DedupMember {
            namespaced_id,
            backend_idx: backend_idx as usize,
            bitrate,
            format: suffix,
        });
    }

    // Only keep groups with 2+ members (actual duplicates)
    groups.retain(|_, members| members.len() >= 2);

    debug!(
        "dedup matcher: found {} duplicate track groups",
        groups.len()
    );
    Ok(groups)
}

/// Find duplicate albums by grouping on normalized fingerprint.
pub async fn find_duplicate_albums(
    db: &SqlitePool,
) -> Result<HashMap<String, Vec<DedupMember>>, FugueError> {
    let rows: Vec<(String, String, i64, String)> =
        sqlx::query_as("SELECT id, COALESCE(artist, ''), backend_idx, name FROM albums")
            .fetch_all(db)
            .await?;

    let mut groups: HashMap<String, Vec<DedupMember>> = HashMap::new();

    for (namespaced_id, artist, backend_idx, name) in rows {
        let fp = album_fingerprint(&artist, &name);
        groups.entry(fp).or_default().push(DedupMember {
            namespaced_id,
            backend_idx: backend_idx as usize,
            bitrate: None,
            format: None,
        });
    }

    groups.retain(|_, members| members.len() >= 2);

    debug!(
        "dedup matcher: found {} duplicate album groups",
        groups.len()
    );
    Ok(groups)
}

/// Insert or update a dedup group.
pub async fn upsert_dedup_group(
    db: &SqlitePool,
    fingerprint: &str,
    entity_type: &str,
) -> Result<(), FugueError> {
    let canonical_id = encode_dedup_id(fingerprint);
    sqlx::query(
        "INSERT INTO dedup_groups (fingerprint, canonical_id, entity_type)
         VALUES (?, ?, ?)
         ON CONFLICT(fingerprint) DO UPDATE SET
           canonical_id = excluded.canonical_id,
           entity_type = excluded.entity_type",
    )
    .bind(fingerprint)
    .bind(canonical_id)
    .bind(entity_type)
    .execute(db)
    .await?;
    Ok(())
}

/// Insert or update a dedup member.
pub async fn upsert_dedup_member(
    db: &SqlitePool,
    fingerprint: &str,
    namespaced_id: &str,
    backend_idx: usize,
    bitrate: Option<i64>,
    format: Option<&str>,
) -> Result<(), FugueError> {
    sqlx::query(
        "INSERT INTO dedup_members (fingerprint, namespaced_id, backend_idx, bitrate, format)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(fingerprint, namespaced_id) DO UPDATE SET
           bitrate = excluded.bitrate,
           format = excluded.format",
    )
    .bind(fingerprint)
    .bind(namespaced_id)
    .bind(backend_idx as i64)
    .bind(bitrate)
    .bind(format)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_track_fingerprint() {
        let fp1 = track_fingerprint(
            "Red Hot Chili Peppers",
            "The Getaway",
            "Dark Necessities",
            Some(1),
        );
        let fp2 = track_fingerprint(
            "red hot chili peppers",
            "the getaway",
            "dark necessities",
            Some(1),
        );
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn test_fingerprint_strips_remaster() {
        let fp1 = album_fingerprint("Pink Floyd", "The Wall");
        let fp2 = album_fingerprint("Pink Floyd", "The Wall (Remastered 2011)");
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn test_fingerprint_strips_brackets() {
        let fp1 = album_fingerprint("Radiohead", "OK Computer");
        let fp2 = album_fingerprint("Radiohead", "OK Computer [Deluxe Edition]");
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn artist_keys_fold_the_spellings_backends_disagree_on() {
        let national = artist_key("The National");
        assert_eq!(national, artist_key("National"));
        assert_eq!(national, artist_key("National, The"));
        assert_eq!(artist_key("Sigur Rós"), artist_key("Sigur Ros"));
        assert_eq!(artist_key("Above & Beyond"), artist_key("Above and Beyond"));
        assert_eq!(artist_key("Guns N' Roses"), artist_key("Guns N’ Roses"));
        assert_eq!(artist_key("AC/DC"), artist_key("ACDC"));
        assert_ne!(artist_key("The National"), artist_key("The Thermals"));
        assert_ne!(artist_key("A Tribe Called Quest"), artist_key("Tribe"));
        assert_eq!(
            artist_key("The National"),
            artist_key("The National feat. Someone")
        );
        assert_eq!(artist_key("National"), artist_key("National ft. Guest"));
        assert_eq!(
            artist_key("National"),
            artist_key("National featuring Guest")
        );
        assert_ne!(artist_key("Sleeping With Sirens"), artist_key("Sleeping"));
        assert_ne!(artist_key("Feat of Strength"), artist_key("of Strength"));
    }

    #[test]
    fn test_different_albums_different_fingerprints() {
        let fp1 = album_fingerprint("Pink Floyd", "The Wall");
        let fp2 = album_fingerprint("Pink Floyd", "Wish You Were Here");
        assert_ne!(fp1, fp2);
    }
}
