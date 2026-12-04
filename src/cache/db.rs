use std::collections::{HashMap, HashSet};

use serde_json::{Number, Value};
use sqlx::SqlitePool;
use tracing::debug;

use crate::dedup::matcher::{artist_key, prefer_artist_label};
use crate::error::FugueError;

// --- Cache meta helpers ---

pub async fn get_cache_meta(db: &SqlitePool, key: &str) -> Result<Option<String>, FugueError> {
    let row: Option<(String,)> = sqlx::query_as("SELECT value FROM cache_meta WHERE key = ?")
        .bind(key)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|(v,)| v))
}

pub async fn set_cache_meta(db: &SqlitePool, key: &str, value: &str) -> Result<(), FugueError> {
    sqlx::query(
        "INSERT INTO cache_meta (key, value, updated_at) VALUES (?, ?, datetime('now'))
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await?;
    Ok(())
}

/// Check if cache for a backend is fresh (updated within `max_age_secs`).
pub async fn is_cache_fresh(
    db: &SqlitePool,
    backend_idx: usize,
    max_age_secs: u64,
) -> Result<bool, FugueError> {
    let key = format!("backend_{}_last_sync", backend_idx);
    let row: Option<(String,)> = sqlx::query_as("SELECT value FROM cache_meta WHERE key = ?")
        .bind(&key)
        .fetch_optional(db)
        .await?;

    if let Some((timestamp,)) = row {
        // Parse and check age
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT (strftime('%s', 'now') - strftime('%s', ?)) as age")
                .bind(&timestamp)
                .fetch_optional(db)
                .await?;

        if let Some((age,)) = row {
            return Ok(age < max_age_secs as i64);
        }
    }
    Ok(false)
}

// --- Artist CRUD ---

pub async fn upsert_artist(
    db: &SqlitePool,
    id: &str,
    backend_idx: usize,
    original_id: &str,
    name: &str,
    album_count: i64,
    data_json: &str,
) -> Result<(), FugueError> {
    sqlx::query(
        "INSERT INTO artists (id, backend_idx, original_id, name, name_norm, album_count, data_json, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, datetime('now'))
         ON CONFLICT(id) DO UPDATE SET
           name = excluded.name, name_norm = excluded.name_norm,
           album_count = excluded.album_count, data_json = excluded.data_json,
           updated_at = excluded.updated_at",
    )
    .bind(id)
    .bind(backend_idx as i64)
    .bind(original_id)
    .bind(name)
    .bind(artist_key(name))
    .bind(album_count)
    .bind(data_json)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn get_all_artists(db: &SqlitePool) -> Result<Vec<Value>, FugueError> {
    let rows: Vec<(String,)> = sqlx::query_as("SELECT data_json FROM artists ORDER BY name_norm")
        .fetch_all(db)
        .await?;

    let artists: Vec<Value> = rows
        .into_iter()
        .filter_map(|(json,)| serde_json::from_str(&json).ok())
        .collect();

    debug!("cache get_all_artists count={}", artists.len());
    Ok(artists)
}

// --- Album CRUD ---

pub async fn upsert_album(
    db: &SqlitePool,
    id: &str,
    backend_idx: usize,
    original_id: &str,
    name: &str,
    artist: Option<&str>,
    artist_id: Option<&str>,
    year: Option<i64>,
    genre: Option<&str>,
    song_count: i64,
    duration: i64,
    data_json: &str,
) -> Result<(), FugueError> {
    sqlx::query(
        "INSERT INTO albums (id, backend_idx, original_id, name, name_norm, artist, artist_id, year, genre, song_count, duration, data_json, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'))
         ON CONFLICT(id) DO UPDATE SET
           name = excluded.name, name_norm = excluded.name_norm,
           artist = excluded.artist, artist_id = excluded.artist_id,
           year = excluded.year, genre = excluded.genre,
           song_count = excluded.song_count, duration = excluded.duration,
           data_json = excluded.data_json, updated_at = excluded.updated_at",
    )
    .bind(id)
    .bind(backend_idx as i64)
    .bind(original_id)
    .bind(name)
    .bind(name.to_lowercase().trim().to_string())
    .bind(artist)
    .bind(artist_id)
    .bind(year)
    .bind(genre)
    .bind(song_count)
    .bind(duration)
    .bind(data_json)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn get_all_albums(
    db: &SqlitePool,
    sort: &str,
    size: usize,
    offset: usize,
) -> Result<Vec<Value>, FugueError> {
    let order = match sort {
        "newest" => "updated_at DESC",
        "alphabeticalByName" => "name_norm ASC",
        "alphabeticalByArtist" => "LOWER(COALESCE(artist, '')) ASC, name_norm ASC",
        "byYear" => "year ASC, name_norm ASC",
        _ => "name_norm ASC",
    };

    let query = format!(
        "SELECT data_json FROM albums ORDER BY {} LIMIT ? OFFSET ?",
        order
    );

    let rows: Vec<(String,)> = sqlx::query_as(&query)
        .bind(size as i64)
        .bind(offset as i64)
        .fetch_all(db)
        .await?;

    let albums: Vec<Value> = rows
        .into_iter()
        .filter_map(|(json,)| serde_json::from_str(&json).ok())
        .collect();

    debug!("cache get_all_albums sort={} count={}", sort, albums.len());
    Ok(albums)
}

pub async fn get_albums_by_artist(
    db: &SqlitePool,
    artist_id: &str,
) -> Result<Vec<Value>, FugueError> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT data_json FROM albums WHERE artist_id = ? ORDER BY COALESCE(year, 0), name_norm",
    )
    .bind(artist_id)
    .fetch_all(db)
    .await?;

    Ok(rows
        .into_iter()
        .filter_map(|(json,)| serde_json::from_str(&json).ok())
        .collect())
}

// --- Track CRUD ---

pub async fn upsert_track(
    db: &SqlitePool,
    id: &str,
    backend_idx: usize,
    original_id: &str,
    title: &str,
    artist: Option<&str>,
    album: Option<&str>,
    album_id: Option<&str>,
    track_number: Option<i64>,
    duration: Option<i64>,
    bitrate: Option<i64>,
    content_type: Option<&str>,
    suffix: Option<&str>,
    data_json: &str,
) -> Result<(), FugueError> {
    sqlx::query(
        "INSERT INTO tracks (id, backend_idx, original_id, title, title_norm, artist, album, album_id, track_number, duration, bitrate, content_type, suffix, data_json, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'))
         ON CONFLICT(id) DO UPDATE SET
           title = excluded.title, title_norm = excluded.title_norm,
           artist = excluded.artist, album = excluded.album,
           album_id = excluded.album_id, track_number = excluded.track_number,
           duration = excluded.duration, bitrate = excluded.bitrate,
           content_type = excluded.content_type, suffix = excluded.suffix,
           data_json = excluded.data_json, updated_at = excluded.updated_at",
    )
    .bind(id)
    .bind(backend_idx as i64)
    .bind(original_id)
    .bind(title)
    .bind(title.to_lowercase().trim().to_string())
    .bind(artist)
    .bind(album)
    .bind(album_id)
    .bind(track_number)
    .bind(duration)
    .bind(bitrate)
    .bind(content_type)
    .bind(suffix)
    .bind(data_json)
    .execute(db)
    .await?;
    Ok(())
}

/// Tracks already stored with namespaced ids. Used when a backend has no
/// `getRandomSongs` (Bandcamp) so shuffle still returns real songs.
pub async fn random_tracks(
    db: &SqlitePool,
    backend_idx: usize,
    limit: usize,
) -> Result<Vec<Value>, FugueError> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT data_json FROM tracks WHERE backend_idx = ? ORDER BY RANDOM() LIMIT ?",
    )
    .bind(backend_idx as i64)
    .bind(limit as i64)
    .fetch_all(db)
    .await?;

    Ok(rows
        .into_iter()
        .filter_map(|(json,)| serde_json::from_str(&json).ok())
        .collect())
}

pub async fn search_cached(
    db: &SqlitePool,
    query: &str,
    artist_count: usize,
    album_count: usize,
    song_count: usize,
) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>), FugueError> {
    let pattern = format!("%{}%", query.to_lowercase());

    // Artists: one row per person, even when Jellyfin and Bandcamp spell
    // the name differently. Match the display name and the folded key.
    let artist_rows: Vec<(String, i64, String)> =
        sqlx::query_as("SELECT name, album_count, data_json FROM artists")
            .fetch_all(db)
            .await?;
    let artist_rows: Vec<(String, i64, String)> = artist_rows
        .into_iter()
        .filter(|(name, _, _)| artist_matches(name, query))
        .collect();
    let artists = collapse_artist_rows(artist_rows)
        .into_iter()
        .take(artist_count)
        .collect::<Vec<_>>();

    // Albums: exclude hidden dedup members (keep best-scored only)
    let albums: Vec<(String,)> = sqlx::query_as(
        "SELECT data_json FROM albums
         WHERE name_norm LIKE ?
         AND id NOT IN (
           SELECT dm.namespaced_id FROM dedup_members dm
           JOIN dedup_groups dg ON dg.fingerprint = dm.fingerprint
           WHERE dg.entity_type = 'album'
           AND dm.namespaced_id != (
             SELECT dm2.namespaced_id FROM dedup_members dm2
             WHERE dm2.fingerprint = dm.fingerprint
             ORDER BY dm2.score DESC, dm2.rowid ASC
             LIMIT 1
           )
         )
         LIMIT ?",
    )
    .bind(&pattern)
    .bind(album_count as i64)
    .fetch_all(db)
    .await?;

    // Tracks: exclude hidden dedup members (keep best-scored only)
    let songs: Vec<(String,)> = sqlx::query_as(
        "SELECT data_json FROM tracks
         WHERE title_norm LIKE ?
         AND id NOT IN (
           SELECT dm.namespaced_id FROM dedup_members dm
           JOIN dedup_groups dg ON dg.fingerprint = dm.fingerprint
           WHERE dg.entity_type = 'track'
           AND dm.namespaced_id != (
             SELECT dm2.namespaced_id FROM dedup_members dm2
             WHERE dm2.fingerprint = dm.fingerprint
             ORDER BY dm2.score DESC, dm2.rowid ASC
             LIMIT 1
           )
         )
         LIMIT ?",
    )
    .bind(&pattern)
    .bind(song_count as i64)
    .fetch_all(db)
    .await?;

    debug!(
        "cache search query={} artists={} albums={} songs={}",
        query,
        artists.len(),
        albums.len(),
        songs.len()
    );

    Ok((
        artists,
        albums
            .into_iter()
            .filter_map(|(j,)| serde_json::from_str(&j).ok())
            .collect(),
        songs
            .into_iter()
            .filter_map(|(j,)| serde_json::from_str(&j).ok())
            .collect(),
    ))
}

/// Remove all cached data for a given backend (before re-syncing).
pub async fn clear_backend(db: &SqlitePool, backend_idx: usize) -> Result<(), FugueError> {
    let idx = backend_idx as i64;
    sqlx::query("DELETE FROM tracks WHERE backend_idx = ?")
        .bind(idx)
        .execute(db)
        .await?;
    sqlx::query("DELETE FROM albums WHERE backend_idx = ?")
        .bind(idx)
        .execute(db)
        .await?;
    sqlx::query("DELETE FROM artists WHERE backend_idx = ?")
        .bind(idx)
        .execute(db)
        .await?;
    debug!("cache cleared backend_idx={}", backend_idx);
    Ok(())
}

/// Remove a single album and its tracks from the cache.
pub async fn delete_album(db: &SqlitePool, namespaced_id: &str) -> Result<(), FugueError> {
    sqlx::query("DELETE FROM tracks WHERE album_id = ?")
        .bind(namespaced_id)
        .execute(db)
        .await?;
    sqlx::query("DELETE FROM albums WHERE id = ?")
        .bind(namespaced_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Remove stale albums (and their tracks) for a backend that are not in the given set of IDs.
pub async fn delete_stale_albums(
    db: &SqlitePool,
    backend_idx: usize,
    fresh_ids: &std::collections::HashSet<String>,
) -> Result<usize, FugueError> {
    let all_ids: Vec<(String,)> = sqlx::query_as("SELECT id FROM albums WHERE backend_idx = ?")
        .bind(backend_idx as i64)
        .fetch_all(db)
        .await?;

    let mut removed = 0;
    for (id,) in &all_ids {
        if !fresh_ids.contains(id) {
            delete_album(db, id).await?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Remove stale artists for a backend that are not in the given set of IDs.
pub async fn delete_stale_artists(
    db: &SqlitePool,
    backend_idx: usize,
    fresh_ids: &std::collections::HashSet<String>,
) -> Result<usize, FugueError> {
    let all_ids: Vec<(String,)> = sqlx::query_as("SELECT id FROM artists WHERE backend_idx = ?")
        .bind(backend_idx as i64)
        .fetch_all(db)
        .await?;

    let mut removed = 0;
    for (id,) in &all_ids {
        if !fresh_ids.contains(id) {
            sqlx::query("DELETE FROM artists WHERE id = ?")
                .bind(id)
                .execute(db)
                .await?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Get deduplicated albums. For albums that exist in dedup_groups, only return
/// the best member (highest score). Non-duplicate albums pass through unchanged.
pub async fn get_all_albums_deduped(
    db: &SqlitePool,
    sort: &str,
    size: usize,
    offset: usize,
) -> Result<Vec<Value>, FugueError> {
    // Get the IDs of albums that are NOT the best member of their dedup group
    // (i.e., the ones we want to hide)
    let hidden_ids: Vec<(String,)> = sqlx::query_as(
        "SELECT dm.namespaced_id FROM dedup_members dm
         JOIN dedup_groups dg ON dg.fingerprint = dm.fingerprint
         WHERE dg.entity_type = 'album'
         AND dm.namespaced_id != (
           SELECT dm2.namespaced_id FROM dedup_members dm2
           WHERE dm2.fingerprint = dm.fingerprint
           ORDER BY dm2.score DESC, dm2.rowid ASC
           LIMIT 1
         )",
    )
    .fetch_all(db)
    .await?;

    let hidden: std::collections::HashSet<String> =
        hidden_ids.into_iter().map(|(id,)| id).collect();

    // Get all albums, then filter out hidden ones
    let order = match sort {
        "newest" => "updated_at DESC",
        "alphabeticalByName" => "name_norm ASC",
        "alphabeticalByArtist" => "LOWER(COALESCE(artist, '')) ASC, name_norm ASC",
        "byYear" => "year ASC, name_norm ASC",
        _ => "name_norm ASC",
    };

    let query = format!("SELECT id, data_json FROM albums ORDER BY {}", order);
    let rows: Vec<(String, String)> = sqlx::query_as(&query).fetch_all(db).await?;

    let albums: Vec<Value> = rows
        .into_iter()
        .filter(|(id, _)| !hidden.contains(id))
        .filter_map(|(_, json)| serde_json::from_str(&json).ok())
        .skip(offset)
        .take(size)
        .collect();

    debug!(
        "cache get_all_albums_deduped sort={} count={} hidden={}",
        sort,
        albums.len(),
        hidden.len()
    );
    Ok(albums)
}

/// Get deduplicated artists. Groups by normalized name, keeps the version
/// with the most albums but patches albumCount to reflect the total unique
/// albums across all backends (after album dedup).
pub async fn get_all_artists_deduped(db: &SqlitePool) -> Result<Vec<Value>, FugueError> {
    let rows: Vec<(String, String, i64, String)> =
        sqlx::query_as("SELECT id, name, album_count, data_json FROM artists")
            .fetch_all(db)
            .await?;
    let counts = album_counts_by_artist_key(db).await?;

    let mut grouped: HashMap<String, (i64, String, String, Vec<String>)> = HashMap::new();
    for (id, name, album_count, data_json) in rows {
        let key = artist_key(&name);
        match grouped.get_mut(&key) {
            Some((best_count, best_name, best_json, ids)) => {
                ids.push(id.clone());
                if prefer_artist_label(album_count, &name, *best_count, best_name) {
                    *best_count = album_count;
                    *best_name = name;
                    *best_json = data_json;
                }
            }
            None => {
                grouped.insert(key, (album_count, name, data_json, vec![id]));
            }
        }
    }

    let mut artists = Vec::new();
    for (key, (stored_count, _, json_str, _)) in grouped {
        let mut artist: Value = match serde_json::from_str(&json_str) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let counted = counts.get(&key).copied().unwrap_or(0);
        let album_count = if counted > 0 { counted } else { stored_count };
        if let Some(obj) = artist.as_object_mut() {
            obj.insert(
                "albumCount".into(),
                Value::Number(Number::from(album_count.max(0))),
            );
        }
        artists.push(artist);
    }
    artists.sort_by(|a, b| {
        let an = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let bn = b.get("name").and_then(|n| n.as_str()).unwrap_or("");
        an.to_lowercase().cmp(&bn.to_lowercase())
    });

    debug!("cache get_all_artists_deduped count={}", artists.len());
    Ok(artists)
}

/// Find every namespaced artist id that is the same person or group.
pub async fn find_artist_ids_by_name(
    db: &SqlitePool,
    artist_namespaced_id: &str,
) -> Result<Vec<(String, i64)>, FugueError> {
    let rows: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT id, name, backend_idx FROM artists")
            .fetch_all(db)
            .await?;

    let Some(key) = rows
        .iter()
        .find(|(id, _, _)| id == artist_namespaced_id)
        .map(|(_, name, _)| artist_key(name))
    else {
        return Ok(vec![]);
    };

    Ok(rows
        .into_iter()
        .filter(|(_, name, _)| artist_key(name) == key)
        .map(|(id, _, backend_idx)| (id, backend_idx))
        .collect())
}

fn artist_matches(name: &str, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return false;
    }
    let needle = query.to_lowercase();
    name.to_lowercase().contains(&needle) || artist_key(name).contains(&artist_key(query))
}

fn collapse_artist_rows(rows: Vec<(String, i64, String)>) -> Vec<Value> {
    let mut grouped: HashMap<String, (i64, String, Value)> = HashMap::new();
    for (name, album_count, data_json) in rows {
        let Ok(artist) = serde_json::from_str::<Value>(&data_json) else {
            continue;
        };
        let key = artist_key(&name);
        let replace = match grouped.get(&key) {
            Some((best_count, best_name, _)) => {
                prefer_artist_label(album_count, &name, *best_count, best_name)
            }
            None => true,
        };
        if replace {
            grouped.insert(key, (album_count, name, artist));
        }
    }
    let mut artists: Vec<Value> = grouped.into_values().map(|(_, _, artist)| artist).collect();
    artists.sort_by(|a, b| {
        let an = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let bn = b.get("name").and_then(|n| n.as_str()).unwrap_or("");
        an.to_lowercase().cmp(&bn.to_lowercase())
    });
    artists
}

/// Unique albums per folded artist name. An album counts when its artist id
/// belongs to that person, or when the album's own artist string folds to them.
async fn album_counts_by_artist_key(db: &SqlitePool) -> Result<HashMap<String, i64>, FugueError> {
    let artists: Vec<(String, String)> = sqlx::query_as("SELECT id, name FROM artists")
        .fetch_all(db)
        .await?;
    let id_to_key: HashMap<String, String> = artists
        .into_iter()
        .map(|(id, name)| (id, artist_key(&name)))
        .collect();

    let albums: Vec<(Option<String>, Option<String>, String, Option<String>)> = sqlx::query_as(
        "SELECT alb.artist_id, alb.artist, alb.id,
            (SELECT dm.fingerprint FROM dedup_members dm
             JOIN dedup_groups dg ON dg.fingerprint = dm.fingerprint
             WHERE dm.namespaced_id = alb.id AND dg.entity_type = 'album'
             LIMIT 1)
         FROM albums alb",
    )
    .fetch_all(db)
    .await?;

    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    for (artist_id, artist_name, album_id, fingerprint) in albums {
        let identity = fingerprint.unwrap_or(album_id);
        let mut keys = Vec::new();
        if let Some(artist_id) = artist_id {
            if let Some(key) = id_to_key.get(&artist_id) {
                keys.push(key.clone());
            }
        }
        if let Some(artist_name) = artist_name {
            let key = artist_key(&artist_name);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        for key in keys {
            seen.entry(key).or_default().insert(identity.clone());
        }
    }

    Ok(seen
        .into_iter()
        .map(|(key, albums)| (key, albums.len() as i64))
        .collect())
}

/// Folded artist key to `(namespaced id, display name)` using the same
/// choice as the artist index: more albums, then the longer spelling.
pub async fn canonical_artist_map(
    db: &SqlitePool,
) -> Result<HashMap<String, (String, String)>, FugueError> {
    let rows: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT id, name, album_count FROM artists")
            .fetch_all(db)
            .await?;

    let mut best: HashMap<String, (i64, String, String)> = HashMap::new();
    for (id, name, album_count) in rows {
        let key = artist_key(&name);
        let replace = match best.get(&key) {
            Some((count, existing_name, _)) => {
                prefer_artist_label(album_count, &name, *count, existing_name)
            }
            None => true,
        };
        if replace {
            best.insert(key, (album_count, name, id));
        }
    }

    Ok(best
        .into_iter()
        .map(|(key, (_, name, id))| (key, (id, name)))
        .collect())
}

/// File extension stored for a track, used to avoid transcoding a file the
/// client can already play.
pub async fn track_suffix(db: &SqlitePool, namespaced_id: &str) -> Option<String> {
    let row: Option<(Option<String>,)> = sqlx::query_as("SELECT suffix FROM tracks WHERE id = ?")
        .bind(namespaced_id)
        .fetch_optional(db)
        .await
        .ok()?;
    row.and_then(|(suffix,)| suffix.filter(|value| !value.is_empty()))
}

/// Get total counts for cache status.
pub async fn cache_stats(db: &SqlitePool) -> Result<(i64, i64, i64), FugueError> {
    let artists: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM artists")
        .fetch_one(db)
        .await?;
    let albums: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM albums")
        .fetch_one(db)
        .await?;
    let tracks: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tracks")
        .fetch_one(db)
        .await?;
    Ok((artists.0, albums.0, tracks.0))
}
