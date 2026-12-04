use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::dedup::matcher::{artist_key, prefer_artist_label};
use crate::id::encode_id;

/// Trait to rewrite all Subsonic IDs in a JSON value to be namespaced.
pub trait NamespaceIds {
    fn namespace_ids(&mut self, backend_idx: usize);
}

/// The list of JSON keys that contain Subsonic IDs and should be namespaced.
const ID_FIELDS: &[&str] = &[
    "id",
    "parent",
    "coverArt",
    "artistId",
    "albumId",
    "songId",
    "playlistId",
];

impl NamespaceIds for Value {
    fn namespace_ids(&mut self, backend_idx: usize) {
        match self {
            Value::Object(map) => {
                // Rewrite known ID fields
                for field in ID_FIELDS {
                    if let Some(val) = map.get_mut(*field) {
                        if let Some(id_str) = val.as_str() {
                            *val = Value::String(encode_id(backend_idx, id_str));
                        }
                    }
                }
                // Recurse into all values
                for val in map.values_mut() {
                    val.namespace_ids(backend_idx);
                }
            }
            Value::Array(arr) => {
                for val in arr {
                    val.namespace_ids(backend_idx);
                }
            }
            _ => {}
        }
    }
}

/// Extract and merge artist index arrays from multiple backend responses.
/// Each backend returns {"artists": {"index": [{"name": "A", "artist": [...]}, ...]}}.
/// We merge indexes by letter and combine artist lists.
pub fn merge_artist_indexes(responses: Vec<(usize, Value)>) -> Value {
    let mut by_artist: HashMap<String, Value> = HashMap::new();

    for (backend_idx, mut resp) in responses {
        // Bandcamp returns the artist index under `index` / `indexes`, not `artists`.
        if resp.get("artists").is_none() {
            if let Some(indexes) = resp.get("indexes").cloned() {
                if let Some(obj) = resp.as_object_mut() {
                    obj.insert("artists".into(), indexes);
                }
            }
        }
        if let Some(artists) = resp.get_mut("artists") {
            artists.namespace_ids(backend_idx);
            if let Some(indexes) = artists.get("index").and_then(|index| index.as_array()) {
                for idx in indexes {
                    if let Some(artist_arr) = idx.get("artist").and_then(|a| a.as_array()) {
                        for artist in artist_arr {
                            keep_richer_artist(&mut by_artist, artist.clone());
                        }
                    }
                }
            }
        }
    }

    let mut index_map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for artist in by_artist.into_values() {
        let name = artist.get("name").and_then(|n| n.as_str()).unwrap_or("#");
        let letter = index_letter(name);
        index_map.entry(letter).or_default().push(artist);
    }

    let indexes: Vec<Value> = index_map
        .into_iter()
        .map(|(name, mut artists)| {
            artists.sort_by(|a, b| {
                let a_name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let b_name = b.get("name").and_then(|n| n.as_str()).unwrap_or("");
                a_name.to_lowercase().cmp(&b_name.to_lowercase())
            });
            serde_json::json!({
                "name": name,
                "artist": artists,
            })
        })
        .collect();

    serde_json::json!({
        "artists": {
            "ignoredArticles": "The El La Los Las Le Les",
            "index": indexes,
        }
    })
}

fn keep_richer_artist(into: &mut HashMap<String, Value>, artist: Value) {
    let name = artist
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string();
    let key = artist_key(&name);
    let count = artist
        .get("albumCount")
        .and_then(|c| c.as_i64())
        .unwrap_or(0);
    let replace = match into.get(&key) {
        Some(existing) => {
            let existing_count = existing
                .get("albumCount")
                .and_then(|c| c.as_i64())
                .unwrap_or(0);
            let existing_name = existing.get("name").and_then(|n| n.as_str()).unwrap_or("");
            prefer_artist_label(count, &name, existing_count, existing_name)
        }
        None => true,
    };
    if replace {
        into.insert(key, artist);
    }
}

/// `canon` maps [`artist_key`] to `(namespaced artist id, display name)`.
///
/// Album lists and songs keep whatever spelling each backend stored. Clients
/// that group by `artist` or `artistId` then show the same person twice.
/// Rewrite those fields to the one label the artist index already picked.
pub fn canonicalize_artist_fields(value: &mut Value, canon: &HashMap<String, (String, String)>) {
    match value {
        Value::Array(items) => {
            for item in items {
                canonicalize_artist_fields(item, canon);
            }
        }
        Value::Object(map) => {
            let artist_key_hit = rewritten_credit(map, "artist", canon);
            let album_artist_hit = rewritten_credit(map, "albumArtist", canon);
            if let Some(key) = artist_key_hit.or(album_artist_hit) {
                if let Some((id, _)) = canon.get(&key) {
                    map.insert("artistId".into(), Value::String(id.clone()));
                }
            }
            for child in map.values_mut() {
                canonicalize_artist_fields(child, canon);
            }
        }
        _ => {}
    }
}

/// Returns the folded key when this field named a known artist.
fn rewritten_credit(
    map: &mut serde_json::Map<String, Value>,
    field: &str,
    canon: &HashMap<String, (String, String)>,
) -> Option<String> {
    let name = map.get(field).and_then(|value| value.as_str())?.to_string();
    if name.trim().is_empty() {
        return None;
    }
    let key = artist_key(&name);
    let (_, canon_name) = canon.get(&key)?;
    if name != *canon_name {
        map.insert(field.to_string(), Value::String(canon_name.clone()));
    }
    Some(key)
}

fn index_letter(name: &str) -> String {
    let stripped = name
        .trim()
        .strip_prefix("The ")
        .or_else(|| name.trim().strip_prefix("the "))
        .unwrap_or(name.trim());
    stripped
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .filter(|letter| letter.chars().next().is_some_and(|c| c.is_alphabetic()))
        .unwrap_or_else(|| "#".into())
}

/// Merge album lists from multiple backends.
pub fn merge_album_lists(
    responses: Vec<(usize, Value)>,
    list_type: &str,
    size: usize,
    offset: usize,
) -> Value {
    let mut all_albums: Vec<Value> = Vec::new();

    for (backend_idx, mut resp) in responses {
        // Try albumList2 first, then albumList
        let key = if resp.get("albumList2").is_some() {
            "albumList2"
        } else {
            "albumList"
        };

        if let Some(list) = resp.get_mut(key) {
            list.namespace_ids(backend_idx);
            if let Some(albums) = list.get("album").and_then(|a| a.as_array()) {
                all_albums.extend(albums.clone());
            }
        }
    }

    // Sort based on type
    match list_type {
        "newest" => {
            all_albums.sort_by(|a, b| {
                let a_created = a.get("created").and_then(|c| c.as_str()).unwrap_or("");
                let b_created = b.get("created").and_then(|c| c.as_str()).unwrap_or("");
                b_created.cmp(a_created) // reverse for newest first
            });
        }
        "alphabeticalByName" => {
            all_albums.sort_by(|a, b| {
                let a_name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let b_name = b.get("name").and_then(|n| n.as_str()).unwrap_or("");
                a_name.to_lowercase().cmp(&b_name.to_lowercase())
            });
        }
        "alphabeticalByArtist" => {
            all_albums.sort_by(|a, b| {
                let a_artist = a.get("artist").and_then(|n| n.as_str()).unwrap_or("");
                let b_artist = b.get("artist").and_then(|n| n.as_str()).unwrap_or("");
                a_artist.to_lowercase().cmp(&b_artist.to_lowercase())
            });
        }
        "random" => {
            use rand::seq::SliceRandom;
            let mut rng = rand::rng();
            all_albums.shuffle(&mut rng);
        }
        _ => {} // For other types, keep original order
    }

    // Apply offset and size
    let paginated: Vec<Value> = all_albums.into_iter().skip(offset).take(size).collect();

    serde_json::json!({
        "albumList2": {
            "album": paginated,
        }
    })
}

/// Merge search results from multiple backends.
pub fn merge_search_results(
    responses: Vec<(usize, Value)>,
    artist_count: usize,
    album_count: usize,
    song_count: usize,
) -> Value {
    let mut all_artists = Vec::new();
    let mut all_albums = Vec::new();
    let mut all_songs = Vec::new();

    for (backend_idx, mut resp) in responses {
        // Try searchResult3 first, then searchResult2
        let key = if resp.get("searchResult3").is_some() {
            "searchResult3"
        } else {
            "searchResult2"
        };

        if let Some(result) = resp.get_mut(key) {
            result.namespace_ids(backend_idx);

            if let Some(artists) = result.get("artist").and_then(|a| a.as_array()) {
                all_artists.extend(artists.clone());
            }
            if let Some(albums) = result.get("album").and_then(|a| a.as_array()) {
                all_albums.extend(albums.clone());
            }
            if let Some(songs) = result.get("song").and_then(|a| a.as_array()) {
                all_songs.extend(songs.clone());
            }
        }
    }

    let mut seen = HashMap::new();
    for artist in all_artists {
        keep_richer_artist(&mut seen, artist);
    }
    let mut all_artists: Vec<Value> = seen.into_values().collect();
    all_artists.sort_by(|a, b| {
        let an = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let bn = b.get("name").and_then(|n| n.as_str()).unwrap_or("");
        an.to_lowercase().cmp(&bn.to_lowercase())
    });
    all_artists.truncate(artist_count);
    all_albums.truncate(album_count);
    all_songs.truncate(song_count);

    serde_json::json!({
        "searchResult3": {
            "artist": all_artists,
            "album": all_albums,
            "song": all_songs,
        }
    })
}

/// Merge playlists from multiple backends.
pub fn merge_playlists(responses: Vec<(usize, Value)>) -> Value {
    let mut all_playlists = Vec::new();

    for (backend_idx, mut resp) in responses {
        if let Some(playlists) = resp.get_mut("playlists") {
            playlists.namespace_ids(backend_idx);
            if let Some(playlist_arr) = playlists.get("playlist").and_then(|p| p.as_array()) {
                all_playlists.extend(playlist_arr.clone());
            }
        }
    }

    serde_json::json!({
        "playlists": {
            "playlist": all_playlists,
        }
    })
}

/// Merge random songs from multiple backends.
pub fn merge_random_songs(responses: Vec<(usize, Value)>, size: usize) -> Value {
    use rand::seq::SliceRandom;

    let mut all_songs = Vec::new();

    for (backend_idx, mut resp) in responses {
        if let Some(random_songs) = resp.get_mut("randomSongs") {
            random_songs.namespace_ids(backend_idx);
            if let Some(songs) = random_songs.get("song").and_then(|s| s.as_array()) {
                all_songs.extend(songs.clone());
            }
        }
    }

    let mut rng = rand::rng();
    all_songs.shuffle(&mut rng);
    all_songs.truncate(size);

    serde_json::json!({
        "randomSongs": {
            "song": all_songs,
        }
    })
}

/// Merge starred items from multiple backends.
pub fn merge_starred(responses: Vec<(usize, Value)>) -> Value {
    let mut all_artists = Vec::new();
    let mut all_albums = Vec::new();
    let mut all_songs = Vec::new();

    for (backend_idx, mut resp) in responses {
        let key = if resp.get("starred2").is_some() {
            "starred2"
        } else {
            "starred"
        };

        if let Some(starred) = resp.get_mut(key) {
            starred.namespace_ids(backend_idx);

            if let Some(artists) = starred.get("artist").and_then(|a| a.as_array()) {
                all_artists.extend(artists.clone());
            }
            if let Some(albums) = starred.get("album").and_then(|a| a.as_array()) {
                all_albums.extend(albums.clone());
            }
            if let Some(songs) = starred.get("song").and_then(|a| a.as_array()) {
                all_songs.extend(songs.clone());
            }
        }
    }

    serde_json::json!({
        "starred2": {
            "artist": all_artists,
            "album": all_albums,
            "song": all_songs,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_artist_when_the_backends_spell_the_name_differently() {
        let jellyfin = json!({
            "artists": {
                "index": [{
                    "name": "T",
                    "artist": [{"id": "jf", "name": "The National", "albumCount": 2}]
                }]
            }
        });
        let bandcamp = json!({
            "artists": {
                "index": [{
                    "name": "N",
                    "artist": [{"id": "bc", "name": "National", "albumCount": 4}]
                }]
            }
        });
        let merged = merge_artist_indexes(vec![(0, jellyfin), (1, bandcamp)]);
        let artists = merged["artists"]["index"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|bucket| bucket["artist"].as_array().unwrap().clone())
            .collect::<Vec<_>>();
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0]["name"], json!("National"));
        assert_eq!(artists[0]["albumCount"], json!(4));
    }

    #[test]
    fn album_and_song_credits_use_the_canonical_artist() {
        let mut album = json!({
            "id": "alb",
            "name": "High Violet",
            "artist": "The National",
            "artistId": "jf-artist",
            "song": [{
                "id": "s",
                "title": "Bloodbuzz Ohio",
                "artist": "National feat. Guest",
                "albumArtist": "The National",
                "artistId": "other"
            }]
        });
        let mut canon = HashMap::new();
        canon.insert(
            artist_key("The National"),
            ("bc-artist".to_string(), "National".to_string()),
        );
        canonicalize_artist_fields(&mut album, &canon);
        assert_eq!(album["name"], json!("High Violet"));
        assert_eq!(album["id"], json!("alb"));
        assert_eq!(album["artist"], json!("National"));
        assert_eq!(album["artistId"], json!("bc-artist"));
        assert_eq!(album["song"][0]["artist"], json!("National"));
        assert_eq!(album["song"][0]["albumArtist"], json!("National"));
        assert_eq!(album["song"][0]["artistId"], json!("bc-artist"));
        assert_eq!(album["song"][0]["title"], json!("Bloodbuzz Ohio"));
    }
}
