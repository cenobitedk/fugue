//! Accommodations for Subsonic servers that diverge from the spec.
//!
//! Bandcamp's Subsonic beta (measured 2 December 2026, see
//! <https://github.com/cenobitedk/bandcamp-subsonic-spec>) accepts the same
//! token auth and `f=json` Fugue already sends, then disagrees with Navidrome
//! on method names, wrappers, dates, and which methods exist at all.
//!
//! Callers keep using standard method names. [`plan_call`] rewrites the
//! outbound request, and [`normalize_payload`] / [`reshape`] put the answer
//! back into the shape the rest of Fugue expects.

use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendQuirks {
    None,
    Bandcamp,
}

impl BackendQuirks {
    /// `explicit` comes from `backends[].quirks` (`"bandcamp"` or `"none"`).
    /// When it is unset, a `bandcamp.com` host selects Bandcamp.
    pub fn detect(url: &str, explicit: Option<&str>) -> Self {
        match explicit.map(str::trim).filter(|s| !s.is_empty()) {
            Some(value) if value.eq_ignore_ascii_case("bandcamp") => Self::Bandcamp,
            Some(value) if value.eq_ignore_ascii_case("none") => Self::None,
            Some(_) => Self::None,
            None => {
                if host_is_bandcamp(url) {
                    Self::Bandcamp
                } else {
                    Self::None
                }
            }
        }
    }

    pub fn is_bandcamp(self) -> bool {
        matches!(self, Self::Bandcamp)
    }

    /// Method that actually checks the password.
    ///
    /// Bandcamp's `ping` returns ok for a wrong password. `getLicense` returns
    /// an empty HTTP 500 instead, which is the failure `fugue check` should see.
    pub fn login_probe(self) -> &'static str {
        match self {
            Self::Bandcamp => "getLicense",
            Self::None => "ping",
        }
    }

    /// Bandcamp's `getIndexes` has no `lastModified`, so the usual incremental
    /// check never observes "unchanged" and recrawls the whole collection.
    pub fn uses_fingerprint(self) -> bool {
        self.is_bandcamp()
    }

    fn view_suffix(self) -> bool {
        self.is_bandcamp()
    }
}

/// Host is `bandcamp.com` or a subdomain, ignoring userinfo and port.
pub fn host_is_bandcamp(url: &str) -> bool {
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let host_port = after_scheme.split('/').next().unwrap_or("");
    let host_port = host_port.split('@').next_back().unwrap_or(host_port);
    let host = host_port.split(':').next().unwrap_or("");
    let host = host.trim().to_ascii_lowercase();
    host == "bandcamp.com" || host.ends_with(".bandcamp.com")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reshape {
    Identity,
    AlbumList2ToAlbumList,
    AlbumListToRandomSongs,
    Search3ToSearch2,
    StarredToStarred2,
}

pub struct PlannedCall {
    pub endpoint: String,
    pub params: Vec<(String, String)>,
    pub reshape: Reshape,
    /// Set when the backend has no such method. The value is the inner
    /// Subsonic object, already in the shape `request_json` returns.
    pub local: Option<Value>,
}

/// Rewrite a standard Subsonic call into one Bandcamp implements.
pub fn plan_call(quirks: BackendQuirks, endpoint: &str, params: &[(&str, &str)]) -> PlannedCall {
    let bare = strip_view(endpoint).to_string();
    let mut owned: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();

    if !quirks.is_bandcamp() {
        return planned(bare, owned, Reshape::Identity);
    }

    match bare.as_str() {
        "getAlbumList" => PlannedCall {
            endpoint: "getAlbumList2".into(),
            params: owned,
            reshape: Reshape::AlbumList2ToAlbumList,
            local: None,
        },
        "getRandomSongs" => {
            if !owned.iter().any(|(k, _)| k == "type") {
                owned.push(("type".into(), "random".into()));
            }
            if !owned.iter().any(|(k, _)| k == "size") {
                owned.push(("size".into(), "50".into()));
            }
            PlannedCall {
                endpoint: "getAlbumList2".into(),
                params: owned,
                reshape: Reshape::AlbumListToRandomSongs,
                local: None,
            }
        }
        "search2" | "search3" => {
            ensure_param(&mut owned, "query", "");
            ensure_param(&mut owned, "artistCount", "20");
            ensure_param(&mut owned, "albumCount", "20");
            ensure_param(&mut owned, "songCount", "20");
            PlannedCall {
                endpoint: "search3".into(),
                params: owned,
                reshape: if bare == "search2" {
                    Reshape::Search3ToSearch2
                } else {
                    Reshape::Identity
                },
                local: None,
            }
        }
        "getStarred2" => PlannedCall {
            endpoint: "getStarred".into(),
            params: owned,
            reshape: Reshape::StarredToStarred2,
            local: None,
        },
        "download" => PlannedCall {
            endpoint: "stream".into(),
            params: owned,
            reshape: Reshape::Identity,
            local: None,
        },
        // These never reach Bandcamp's Subsonic app. An empty result keeps
        // the client moving; calling them only logs `bad version`.
        "getLyrics" => local_reply(json!({ "lyrics": {} })),
        "getLyricsBySongId" => local_reply(json!({ "lyricsList": { "structuredLyrics": [] } })),
        "getAlbumInfo" | "getAlbumInfo2" => local_reply(json!({ "albumInfo": {} })),
        "getArtistInfo2" => local_reply(json!({ "artistInfo2": {} })),
        "getSimilarSongs" => local_reply(json!({ "similarSongs": { "song": [] } })),
        "getSimilarSongs2" => local_reply(json!({ "similarSongs2": { "song": [] } })),
        "setRating" => local_reply(json!({})),
        other => planned(other, owned, Reshape::Identity),
    }
}

fn planned(
    endpoint: impl Into<String>,
    params: Vec<(String, String)>,
    reshape: Reshape,
) -> PlannedCall {
    PlannedCall {
        endpoint: endpoint.into(),
        params,
        reshape,
        local: None,
    }
}

fn local_reply(body: Value) -> PlannedCall {
    PlannedCall {
        endpoint: String::new(),
        params: Vec::new(),
        reshape: Reshape::Identity,
        local: Some(body),
    }
}

/// Path segment under `/rest/`. Bandcamp requires `.view` on playlist methods
/// and accepts it on every other method, so Bandcamp calls always send it.
pub fn method_name(quirks: BackendQuirks, endpoint: &str) -> String {
    let bare = strip_view(endpoint);
    if quirks.view_suffix() {
        format!("{bare}.view")
    } else {
        bare.to_string()
    }
}

fn strip_view(endpoint: &str) -> &str {
    endpoint.strip_suffix(".view").unwrap_or(endpoint)
}

fn ensure_param(params: &mut Vec<(String, String)>, key: &str, default: &str) {
    if !params.iter().any(|(k, _)| k == key) {
        params.push((key.to_string(), default.to_string()));
    }
}

/// Bandcamp's private API answers `{ "error": true, "error_message": "bad version" }`
/// with HTTP 200 when a path never reaches the Subsonic app.
pub fn private_api_error(body: &Value) -> Option<String> {
    if body.get("subsonic-response").is_some() {
        return None;
    }
    if body.get("error").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    Some(
        body.get("error_message")
            .and_then(|m| m.as_str())
            .unwrap_or("bad version")
            .to_string(),
    )
}

/// Repair Bandcamp JSON before Fugue caches or merges it.
pub fn normalize_payload(quirks: BackendQuirks, endpoint: &str, value: &mut Value) {
    if !quirks.is_bandcamp() {
        return;
    }
    if strip_view(endpoint) == "getIndexes" {
        normalize_indexes(value);
    }
    walk(value);
    fill_search_album_artists(value);
}

fn normalize_indexes(value: &mut Value) {
    if value.get("indexes").is_some() {
        alias_artists(value);
        return;
    }
    let Some(index) = value.get("index").cloned() else {
        return;
    };
    let looks_like_wrapper = index.get("index").is_some() || index.get("ignoredArticles").is_some();
    if !looks_like_wrapper {
        return;
    }
    if let Some(obj) = value.as_object_mut() {
        obj.remove("index");
        obj.insert("indexes".into(), index);
    }
    alias_artists(value);
}

fn alias_artists(value: &mut Value) {
    if value.get("artists").is_some() {
        return;
    }
    if let Some(indexes) = value.get("indexes").cloned() {
        if let Some(obj) = value.as_object_mut() {
            obj.insert("artists".into(), indexes);
        }
    }
}

const DATE_KEYS: &[&str] = &["created", "starred", "changed", "lastPlayed"];

fn walk(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                walk(item);
            }
        }
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                if DATE_KEYS.iter().any(|candidate| *candidate == key) {
                    if let Some(raw) = map.get(&key).and_then(|v| v.as_str()).map(str::to_string) {
                        if let Some(iso) = parse_bandcamp_date(&raw) {
                            map.insert(key, Value::String(iso));
                        }
                    }
                } else if let Some(child) = map.get_mut(&key) {
                    walk(child);
                }
            }
            if !map.contains_key("name") {
                let label = map
                    .get("value")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if let Some(label) = label {
                    if map.contains_key("songCount") || map.contains_key("albumCount") {
                        map.insert("name".into(), Value::String(label));
                    }
                }
            }
        }
        _ => {}
    }
}

/// `02 Aug 2024 19:34:17 GMT` → `2024-08-02T19:34:17Z`.
///
/// ISO strings sort chronologically. Bandcamp's RFC-ish timestamps do not,
/// so a mixed Jellyfin + Bandcamp "newest" list comes out in the wrong order
/// until these are rewritten.
pub fn parse_bandcamp_date(raw: &str) -> Option<String> {
    let mut parts = raw.split_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month = month_number(parts.next()?)?;
    let year: i32 = parts.next()?.parse().ok()?;
    let time = parts.next()?;
    let zone = parts.next().unwrap_or("GMT");
    if parts.next().is_some() {
        return None;
    }
    if !zone.eq_ignore_ascii_case("GMT") && !zone.eq_ignore_ascii_case("UTC") {
        return None;
    }
    if !(1..=31).contains(&day) || !(1..=9999).contains(&year) {
        return None;
    }
    let mut clocks = time.split(':');
    let hour: u32 = clocks.next()?.parse().ok()?;
    let minute: u32 = clocks.next()?.parse().ok()?;
    let second: u32 = clocks.next()?.parse().ok()?;
    if clocks.next().is_some() || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn month_number(name: &str) -> Option<u32> {
    Some(match name {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    })
}

fn fill_search_album_artists(value: &mut Value) {
    for key in ["searchResult3", "searchResult2"] {
        let Some(result) = value.get(key) else {
            continue;
        };
        let names: HashMap<String, String> = result
            .get("artist")
            .and_then(|a| a.as_array())
            .map(|artists| {
                artists
                    .iter()
                    .filter_map(|artist| {
                        let id = artist.get("id")?.as_str()?.to_string();
                        let name = artist.get("name")?.as_str()?.to_string();
                        Some((id, name))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if names.is_empty() {
            continue;
        }
        let Some(albums) = value
            .get_mut(key)
            .and_then(|result| result.get_mut("album"))
            .and_then(|albums| albums.as_array_mut())
        else {
            continue;
        };
        for album in albums {
            let has_artist = album
                .get("artist")
                .and_then(|a| a.as_str())
                .is_some_and(|s| !s.is_empty());
            if has_artist {
                continue;
            }
            let Some(id) = album
                .get("artistId")
                .and_then(|a| a.as_str())
                .map(str::to_string)
            else {
                continue;
            };
            if let Some(name) = names.get(&id) {
                if let Some(obj) = album.as_object_mut() {
                    obj.insert("artist".into(), Value::String(name.clone()));
                }
            }
        }
    }
}

pub fn reshape(kind: Reshape, mut value: Value) -> Value {
    match kind {
        Reshape::Identity => value,
        Reshape::AlbumList2ToAlbumList => {
            rename_key(&mut value, "albumList2", "albumList");
            value
        }
        Reshape::Search3ToSearch2 => {
            rename_key(&mut value, "searchResult3", "searchResult2");
            value
        }
        Reshape::StarredToStarred2 => {
            rename_key(&mut value, "starred", "starred2");
            value
        }
        Reshape::AlbumListToRandomSongs => album_list_to_random_songs(value),
    }
}

fn rename_key(value: &mut Value, from: &str, to: &str) {
    if value.get(to).is_some() {
        return;
    }
    if let Some(obj) = value.as_object_mut() {
        if let Some(moved) = obj.remove(from) {
            obj.insert(to.to_string(), moved);
        }
    }
}

/// `getRandomSongs` is absent. `getAlbumList2?type=random` returns album rows,
/// including one-track `t:` releases. Keep those and present them as songs.
fn album_list_to_random_songs(value: Value) -> Value {
    let albums = value
        .get("albumList2")
        .or_else(|| value.get("albumList"))
        .and_then(|list| list.get("album"))
        .and_then(|albums| albums.as_array())
        .cloned()
        .unwrap_or_default();

    let songs: Vec<Value> = albums
        .into_iter()
        .filter_map(|album| {
            let song_count = album.get("songCount").and_then(|v| v.as_i64()).unwrap_or(0);
            let id = album.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if song_count > 1 && !id.starts_with("t:") {
                return None;
            }
            let mut song = album;
            if let Some(obj) = song.as_object_mut() {
                if !obj.contains_key("title") {
                    if let Some(name) = obj.get("name").cloned() {
                        obj.insert("title".into(), name);
                    }
                }
            }
            Some(song)
        })
        .collect();

    json!({ "randomSongs": { "song": songs } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_bandcamp_host_and_honors_explicit_override() {
        assert_eq!(
            BackendQuirks::detect("https://bandcamp.com/api/subsonic", None),
            BackendQuirks::Bandcamp
        );
        assert_eq!(
            BackendQuirks::detect("https://user:pass@bandcamp.com:443/api/subsonic", None),
            BackendQuirks::Bandcamp
        );
        assert_eq!(
            BackendQuirks::detect("http://jellyfin.local:8096", None),
            BackendQuirks::None
        );
        assert_eq!(
            BackendQuirks::detect("https://bandcamp.com/api/subsonic", Some("none")),
            BackendQuirks::None
        );
        assert_eq!(
            BackendQuirks::detect("http://127.0.0.1:8096", Some("bandcamp")),
            BackendQuirks::Bandcamp
        );
    }

    #[test]
    fn bandcamp_methods_use_view_suffix() {
        assert_eq!(
            method_name(BackendQuirks::Bandcamp, "getPlaylist"),
            "getPlaylist.view"
        );
        assert_eq!(
            method_name(BackendQuirks::Bandcamp, "getAlbum.view"),
            "getAlbum.view"
        );
        assert_eq!(method_name(BackendQuirks::None, "getAlbum"), "getAlbum");
    }

    #[test]
    fn rewrites_missing_bandcamp_methods() {
        let album_list = plan_call(
            BackendQuirks::Bandcamp,
            "getAlbumList",
            &[("type", "newest")],
        );
        assert_eq!(album_list.endpoint, "getAlbumList2");
        assert_eq!(album_list.reshape, Reshape::AlbumList2ToAlbumList);

        let random = plan_call(BackendQuirks::Bandcamp, "getRandomSongs", &[]);
        assert_eq!(random.endpoint, "getAlbumList2");
        assert!(random
            .params
            .iter()
            .any(|(k, v)| k == "type" && v == "random"));
        assert_eq!(random.reshape, Reshape::AlbumListToRandomSongs);

        let search = plan_call(BackendQuirks::Bandcamp, "search2", &[("query", "low")]);
        assert_eq!(search.endpoint, "search3");
        assert!(search
            .params
            .iter()
            .any(|(k, v)| k == "artistCount" && v == "20"));
        assert_eq!(search.reshape, Reshape::Search3ToSearch2);

        let download = plan_call(BackendQuirks::Bandcamp, "download", &[("id", "t:1")]);
        assert_eq!(download.endpoint, "stream");

        let plain = plan_call(BackendQuirks::None, "getAlbumList", &[]);
        assert_eq!(plain.endpoint, "getAlbumList");
        assert_eq!(plain.reshape, Reshape::Identity);
    }

    #[test]
    fn normalizes_indexes_dates_genres_and_search_artists() {
        let mut payload = json!({
            "index": {
                "ignoredArticles": "",
                "index": [{ "name": "A", "artist": [] }]
            },
            "created": "02 Aug 2024 19:34:17 GMT",
            "genres": {
                "genre": [{ "value": "Ambient", "songCount": 2, "albumCount": 1 }]
            },
            "searchResult3": {
                "artist": [{ "id": "b:1", "name": "Grouper" }],
                "album": [{ "id": "a:9", "artistId": "b:1", "name": "Ruins" }]
            }
        });
        normalize_payload(BackendQuirks::Bandcamp, "getIndexes", &mut payload);

        assert!(payload.get("index").is_none());
        assert_eq!(payload["indexes"]["index"][0]["name"], json!("A"));
        assert_eq!(payload["artists"]["index"][0]["name"], json!("A"));
        assert_eq!(payload["created"], json!("2024-08-02T19:34:17Z"));
        assert_eq!(payload["genres"]["genre"][0]["name"], json!("Ambient"));
        assert_eq!(
            payload["searchResult3"]["album"][0]["artist"],
            json!("Grouper")
        );
    }

    #[test]
    fn parses_bandcamp_dates_and_leaves_other_strings() {
        assert_eq!(
            parse_bandcamp_date("2 Jan 2020 00:00:00 GMT"),
            Some("2020-01-02T00:00:00Z".into())
        );
        assert_eq!(parse_bandcamp_date("2024-08-02T19:34:17Z"), None);
        assert_eq!(parse_bandcamp_date("not a date"), None);
    }

    #[test]
    fn bandcamp_lyrics_are_answered_locally() {
        let lyrics = plan_call(
            BackendQuirks::Bandcamp,
            "getLyricsBySongId",
            &[("id", "t:1")],
        );
        assert_eq!(
            lyrics.local.unwrap()["lyricsList"]["structuredLyrics"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let jellyfin = plan_call(BackendQuirks::None, "getLyricsBySongId", &[("id", "abc")]);
        assert!(jellyfin.local.is_none());
        assert_eq!(jellyfin.endpoint, "getLyricsBySongId");
    }

    #[test]
    fn private_api_body_is_not_a_subsonic_success() {
        let body = json!({"error": true, "error_message": "bad version"});
        assert_eq!(private_api_error(&body).as_deref(), Some("bad version"));
        let ok = json!({"subsonic-response": {"status": "ok"}});
        assert_eq!(private_api_error(&ok), None);
    }

    #[test]
    fn random_songs_keep_track_rows_only() {
        let value = json!({
            "albumList2": {
                "album": [
                    {"id": "a:1", "name": "Full", "songCount": 8},
                    {"id": "t:2", "name": "Single", "songCount": 1, "artist": "Someone"}
                ]
            }
        });
        let songs = reshape(Reshape::AlbumListToRandomSongs, value);
        let list = songs["randomSongs"]["song"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["title"], json!("Single"));
        assert_eq!(list[0]["id"], json!("t:2"));
    }
}
