use md5::{Digest, Md5};
use rand::Rng;
use reqwest::Client;
use serde_json::{json, Value};
use tracing::{debug, error};

use crate::error::FugueError;

/// How a configured server speaks Subsonic.
///
/// `Subsonic` is a normal server such as Navidrome. `Bandcamp` is Bandcamp's
/// Subsonic beta (`https://bandcamp.com/api/subsonic`), which accepts the same
/// token login but rejects a handful of method names and response shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendKind {
    Subsonic,
    Bandcamp,
}

impl BackendKind {
    pub fn parse(kind: &str) -> Self {
        match kind.trim().to_ascii_lowercase().as_str() {
            "bandcamp" => Self::Bandcamp,
            _ => Self::Subsonic,
        }
    }

    pub fn is_bandcamp(self) -> bool {
        matches!(self, Self::Bandcamp)
    }
}

#[derive(Clone)]
pub struct BackendClient {
    pub index: usize,
    pub name: String,
    pub base_url: String,
    pub username: String,
    pub password: String,
    pub weight: i32,
    pub kind: BackendKind,
    http: Client,
}

impl BackendClient {
    pub fn new(
        index: usize,
        name: String,
        base_url: String,
        username: String,
        password: String,
        weight: i32,
        kind: BackendKind,
    ) -> Self {
        let http = Client::builder()
            .pool_max_idle_per_host(4)
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .expect("Failed to build HTTP client");

        Self {
            index,
            name,
            base_url: base_url.trim_end_matches('/').to_string(),
            username,
            password,
            weight,
            kind,
            http,
        }
    }

    pub fn is_bandcamp(&self) -> bool {
        self.kind.is_bandcamp()
    }

    /// Method that actually checks the password.
    ///
    /// Bandcamp's `ping` returns ok for a wrong password and for no password
    /// at all. `getLicense` is the call that fails closed.
    pub fn credential_probe(&self) -> &'static str {
        if self.is_bandcamp() {
            "getLicense"
        } else {
            "ping"
        }
    }

    /// Build the full URL with auth params and extra params encoded in the query string.
    fn build_url(&self, endpoint: &str, extra_params: &[(&str, &str)]) -> String {
        let salt: String = rand::rng()
            .sample_iter(&rand::distr::Alphanumeric)
            .take(16)
            .map(char::from)
            .collect();

        let mut hasher = Md5::new();
        hasher.update(self.password.as_bytes());
        hasher.update(salt.as_bytes());
        let token = hex::encode(hasher.finalize());

        let mut pairs: Vec<(&str, String)> = vec![
            ("u", self.username.clone()),
            ("t", token),
            ("s", salt),
            ("v", "1.16.1".into()),
            ("c", "fugue".into()),
            ("f", "json".into()),
        ];
        for (k, v) in extra_params {
            pairs.push((k, v.to_string()));
        }

        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())))
            .finish();

        let path = self.method_path(endpoint);
        format!("{}/rest/{path}?{query}", self.base_url)
    }

    /// Bandcamp only routes playlist reads and writes when the path ends in `.view`.
    /// The suffix is accepted by Navidrome too, but other servers are left unchanged.
    fn method_path(&self, endpoint: &str) -> String {
        if self.is_bandcamp() && !endpoint.ends_with(".view") {
            format!("{endpoint}.view")
        } else {
            endpoint.to_string()
        }
    }

    /// Rewrite a caller-facing method into one Bandcamp actually implements.
    fn prepare_call(
        &self,
        endpoint: &str,
        extra_params: &[(&str, &str)],
    ) -> (String, Vec<(String, String)>) {
        let mut params: Vec<(String, String)> = extra_params
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let bare = endpoint.trim_end_matches(".view");
        if !self.is_bandcamp() {
            return (bare.to_string(), params);
        }

        let wire = match bare {
            "getAlbumList" => "getAlbumList2",
            "search" | "search2" => "search3",
            "getStarred2" => "getStarred",
            "getRandomSongs" => "getAlbumList2",
            "download" => "stream",
            other => other,
        }
        .to_string();

        if bare == "getRandomSongs" && !params.iter().any(|(k, _)| k == "type") {
            params.push(("type".into(), "random".into()));
        }
        if wire == "search3" {
            if !params.iter().any(|(k, _)| k == "query") {
                params.push(("query".into(), String::new()));
            }
            for key in ["artistCount", "albumCount", "songCount"] {
                if !params.iter().any(|(k, _)| k == key) {
                    params.push((key.into(), "20".into()));
                }
            }
        }
        (wire, params)
    }

    /// Make a request to the backend and parse the JSON response.
    /// Returns the inner subsonic-response object.
    pub async fn request_json(
        &self,
        endpoint: &str,
        extra_params: &[(&str, &str)],
    ) -> Result<Value, FugueError> {
        let (wire, params) = self.prepare_call(endpoint, extra_params);
        let param_refs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let url = self.build_url(&wire, &param_refs);
        debug!(
            "request_json endpoint={} wire={} backend={}",
            endpoint, wire, self.name
        );

        let resp = self.http.get(&url).send().await.map_err(|e| {
            error!("backend {} request failed: {}", self.name, e);
            FugueError::Backend(format!("{}: {e}", self.name))
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if self.is_bandcamp() && status.as_u16() == 500 && body.trim().is_empty() {
                error!(
                    "backend {} rejected the login (empty HTTP 500). Bandcamp accepts salted token auth only.",
                    self.name
                );
                return Err(FugueError::Backend(format!(
                    "{}: HTTP 500 with an empty body (Bandcamp rejected the Fan Settings password)",
                    self.name
                )));
            }
            error!("backend {} returned HTTP {}", self.name, status);
            return Err(FugueError::Backend(format!(
                "{}: HTTP {}",
                self.name, status
            )));
        }

        let json: Value = resp.json::<Value>().await.map_err(|e| {
            error!("backend {} JSON parse error: {}", self.name, e);
            FugueError::Backend(format!("{}: parse error: {e}", self.name))
        })?;

        if json.get("error").and_then(|e| e.as_bool()) == Some(true) {
            let message = json
                .get("error_message")
                .and_then(|m| m.as_str())
                .unwrap_or("bad version");
            error!(
                "backend {} method {} is not a Subsonic route ({message})",
                self.name, wire
            );
            return Err(FugueError::Backend(format!(
                "{}: {wire} is not implemented ({message})",
                self.name
            )));
        }

        // Navidrome wraps in {"subsonic-response": {...}}
        let mut inner = json.get("subsonic-response").cloned().unwrap_or(json);

        // Check for subsonic error
        if inner.get("status").and_then(|s: &Value| s.as_str()) == Some("failed") {
            if let Some(err) = inner.get("error") {
                let code = err
                    .get("code")
                    .and_then(|c: &Value| c.as_u64())
                    .unwrap_or(0) as u32;
                let message = err
                    .get("message")
                    .and_then(|m: &Value| m.as_str())
                    .unwrap_or("Unknown error")
                    .to_string();
                error!(
                    "backend {} subsonic error code={}: {}",
                    self.name, code, message
                );
                return Err(FugueError::Subsonic { code, message });
            }
        }

        if self.is_bandcamp() {
            normalize_bandcamp_response(endpoint, &mut inner);
        }

        Ok(inner)
    }

    /// Make a request to the backend and return the raw response for streaming.
    pub async fn request_stream(
        &self,
        endpoint: &str,
        extra_params: &[(&str, &str)],
    ) -> Result<reqwest::Response, FugueError> {
        let (wire, params) = self.prepare_call(endpoint, extra_params);
        let param_refs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let url = self.build_url(&wire, &param_refs);
        debug!(
            "request_stream endpoint={} wire={} backend={}",
            endpoint, wire, self.name
        );

        let resp = self.http.get(&url).send().await.map_err(|e| {
            error!("backend {} stream request failed: {}", self.name, e);
            FugueError::Backend(format!("{}: {e}", self.name))
        })?;

        if !resp.status().is_success() {
            error!(
                "backend {} stream returned HTTP {}",
                self.name,
                resp.status()
            );
            return Err(FugueError::Backend(format!(
                "{}: HTTP {}",
                self.name,
                resp.status()
            )));
        }

        Ok(resp)
    }
}

/// Make a Bandcamp payload look like the Subsonic shapes Fugue already merges.
fn normalize_bandcamp_response(endpoint: &str, value: &mut Value) {
    promote_index_wrapper(value);
    rewrite_bandcamp_dates(value);
    strip_null_starred(value);

    let bare = endpoint.trim_end_matches(".view");
    if bare == "getRandomSongs" {
        let songs = random_songs_from_album_list(value);
        if let Some(map) = value.as_object_mut() {
            map.insert("randomSongs".into(), json!({ "song": songs }));
        }
    }
}

/// `getIndexes` comes back under `index` instead of `indexes` / `artists`.
fn promote_index_wrapper(value: &mut Value) {
    let Some(wrapper) = value.get("index").cloned() else {
        return;
    };
    let looks_like_index =
        wrapper.get("index").is_some() || wrapper.get("ignoredArticles").is_some();
    if !looks_like_index {
        return;
    }
    if let Some(map) = value.as_object_mut() {
        if !map.contains_key("artists") {
            map.insert("artists".into(), wrapper.clone());
        }
        if !map.contains_key("indexes") {
            map.insert("indexes".into(), wrapper);
        }
    }
}

fn rewrite_bandcamp_dates(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                rewrite_bandcamp_dates(item);
            }
        }
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if matches!(key.as_str(), "created" | "starred" | "changed") {
                    if let Some(text) = child.as_str() {
                        if let Some(iso) = bandcamp_date_to_iso(text) {
                            *child = Value::String(iso);
                            continue;
                        }
                    }
                }
                rewrite_bandcamp_dates(child);
            }
        }
        _ => {}
    }
}

fn strip_null_starred(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                strip_null_starred(item);
            }
        }
        Value::Object(map) => {
            map.retain(|key, child| !(key == "starred" && child.is_null()));
            for child in map.values_mut() {
                strip_null_starred(child);
            }
        }
        _ => {}
    }
}

/// `02 Aug 2024 19:34:17 GMT` → `2024-08-02T19:34:17Z`.
fn bandcamp_date_to_iso(text: &str) -> Option<String> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() != 5 || !matches!(parts[4], "GMT" | "UTC") {
        return None;
    }
    let day: u32 = parts[0].parse().ok()?;
    let month = match parts[1] {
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
    };
    let year: i32 = parts[2].parse().ok()?;
    let time = parts[3];
    let hms: Vec<&str> = time.split(':').collect();
    if hms.len() != 3
        || hms[0].len() != 2
        || hms[1].len() != 2
        || hms[2].len() != 2
        || hms.iter().any(|p| p.parse::<u32>().is_err())
    {
        return None;
    }
    if !(1..=31).contains(&day) || !(1970..=9999).contains(&year) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}T{time}Z"))
}

/// Bandcamp has no `getRandomSongs`. `getAlbumList2?type=random` mixes albums
/// and one-track rows whose id starts with `t:`. Only those rows can be streamed.
fn random_songs_from_album_list(value: &Value) -> Vec<Value> {
    let albums = value
        .get("albumList2")
        .and_then(|list| list.get("album"))
        .and_then(|album| album.as_array())
        .cloned()
        .unwrap_or_default();
    albums
        .into_iter()
        .filter(|album| {
            album
                .get("id")
                .and_then(|id| id.as_str())
                .is_some_and(|id| id.starts_with("t:"))
        })
        .map(|album| {
            let title = album
                .get("name")
                .or_else(|| album.get("title"))
                .cloned()
                .unwrap_or(Value::String(String::new()));
            let mut song = album;
            if let Some(obj) = song.as_object_mut() {
                obj.insert("title".into(), title);
                obj.insert("isDir".into(), json!(false));
                obj.insert("type".into(), json!("music"));
                obj.insert("suffix".into(), json!("mp3"));
                obj.insert("contentType".into(), json!("audio/mpeg"));
            }
            song
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bandcamp_client() -> BackendClient {
        BackendClient::new(
            0,
            "bandcamp".into(),
            "https://bandcamp.com/api/subsonic".into(),
            "fan".into(),
            "secret".into(),
            1,
            BackendKind::Bandcamp,
        )
    }

    fn subsonic_client() -> BackendClient {
        BackendClient::new(
            0,
            "navidrome".into(),
            "http://localhost:4533".into(),
            "admin".into(),
            "secret".into(),
            1,
            BackendKind::Subsonic,
        )
    }

    fn query_param(url: &str, key: &str) -> String {
        let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
        form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    }

    #[test]
    fn bandcamp_url_uses_view_suffix_and_salted_token() {
        let client = bandcamp_client();
        let url = client.build_url("getPlaylist", &[("id", "pl:1")]);
        assert!(url.starts_with("https://bandcamp.com/api/subsonic/rest/getPlaylist.view?"));
        assert_eq!(query_param(&url, "u"), "fan");
        assert_eq!(query_param(&url, "f"), "json");
        assert_eq!(query_param(&url, "v"), "1.16.1");
        assert_eq!(query_param(&url, "c"), "fugue");
        assert_eq!(query_param(&url, "id"), "pl:1");
        let salt = query_param(&url, "s");
        let mut hasher = Md5::new();
        hasher.update(b"secret");
        hasher.update(salt.as_bytes());
        assert_eq!(query_param(&url, "t"), hex::encode(hasher.finalize()));
    }

    #[test]
    fn navidrome_url_has_no_view_suffix() {
        let url = subsonic_client().build_url("getPlaylist", &[]);
        assert!(url.contains("/rest/getPlaylist?"));
        assert!(!url.contains(".view"));
    }

    #[test]
    fn bandcamp_aliases_missing_methods() {
        let client = bandcamp_client();
        let (wire, params) = client.prepare_call("getAlbumList", &[("type", "newest")]);
        assert_eq!(wire, "getAlbumList2");
        assert!(params.iter().any(|(k, v)| k == "type" && v == "newest"));

        let (wire, params) = client.prepare_call("search2", &[("query", "miles")]);
        assert_eq!(wire, "search3");
        assert!(params.iter().any(|(k, v)| k == "query" && v == "miles"));
        assert!(params.iter().any(|(k, v)| k == "artistCount" && v == "20"));
        assert!(params.iter().any(|(k, v)| k == "songCount" && v == "20"));

        let (wire, params) = client.prepare_call("getRandomSongs", &[("size", "10")]);
        assert_eq!(wire, "getAlbumList2");
        assert!(params.iter().any(|(k, v)| k == "type" && v == "random"));

        let (wire, _) = client.prepare_call("download", &[("id", "t:1")]);
        assert_eq!(wire, "stream");

        let (wire, _) = client.prepare_call("getPlaylist", &[]);
        assert_eq!(wire, "getPlaylist");
    }

    #[test]
    fn navidrome_methods_are_not_rewritten() {
        let (wire, params) = subsonic_client().prepare_call("search2", &[("query", "a")]);
        assert_eq!(wire, "search2");
        assert_eq!(params.len(), 1);
    }

    #[test]
    fn bandcamp_indexes_dates_and_random_tracks_are_normalized() {
        let mut value = json!({
            "status": "ok",
            "index": {
                "ignoredArticles": "",
                "index": [{ "name": "A", "artist": [] }]
            },
            "albumList2": {
                "album": [
                    {
                        "id": "a:1",
                        "name": "Album",
                        "created": "02 Aug 2024 19:34:17 GMT",
                        "starred": null
                    },
                    {
                        "id": "t:9",
                        "name": "Loose track",
                        "artist": "Artist",
                        "duration": 180,
                        "created": "2 Aug 2024 00:00:00 UTC"
                    }
                ]
            }
        });
        normalize_bandcamp_response("getRandomSongs", &mut value);

        assert!(value.get("artists").unwrap().get("index").is_some());
        assert!(value
            .get("indexes")
            .unwrap()
            .get("ignoredArticles")
            .is_some());
        let albums = value["albumList2"]["album"].as_array().unwrap();
        assert_eq!(albums[0]["created"], "2024-08-02T19:34:17Z");
        assert!(albums[0].get("starred").is_none());
        assert_eq!(albums[1]["created"], "2024-08-02T00:00:00Z");

        let songs = value["randomSongs"]["song"].as_array().unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0]["id"], "t:9");
        assert_eq!(songs[0]["title"], "Loose track");
        assert_eq!(songs[0]["contentType"], "audio/mpeg");
    }

    #[test]
    fn credential_probe_does_not_trust_bandcamp_ping() {
        assert_eq!(bandcamp_client().credential_probe(), "getLicense");
        assert_eq!(subsonic_client().credential_probe(), "ping");
    }

    #[test]
    fn date_parser_rejects_iso_input() {
        assert_eq!(
            bandcamp_date_to_iso("02 Aug 2024 19:34:17 GMT").as_deref(),
            Some("2024-08-02T19:34:17Z")
        );
        assert!(bandcamp_date_to_iso("2024-08-02T19:34:17Z").is_none());
    }
}
