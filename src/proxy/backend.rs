use md5::{Digest, Md5};
use rand::Rng;
use reqwest::Client;
use serde_json::Value;
use tracing::{debug, error};

use crate::error::FugueError;
use crate::proxy::quirks::{self, BackendQuirks, PlannedCall};

#[derive(Clone)]
pub struct BackendClient {
    pub index: usize,
    pub name: String,
    pub base_url: String,
    pub username: String,
    pub password: String,
    pub weight: i32,
    pub quirks: BackendQuirks,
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
        quirks: Option<&str>,
    ) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();
        let quirks = BackendQuirks::detect(&base_url, quirks);
        // Bandcamp stream and cover art answer with a 302 to a CDN. Follow that
        // hop ourselves so the Subsonic token stays on the first request and the
        // client's Range header is sent to the file host.
        let redirect = if quirks.is_bandcamp() {
            reqwest::redirect::Policy::none()
        } else {
            reqwest::redirect::Policy::default()
        };
        let http = Client::builder()
            .redirect(redirect)
            .pool_max_idle_per_host(4)
            .build()
            .expect("Failed to build HTTP client");

        Self {
            index,
            name,
            base_url,
            username,
            password,
            weight,
            quirks,
            http,
        }
    }

    /// Password check. Bandcamp `ping` succeeds even when the password is wrong.
    pub async fn probe_login(&self) -> Result<Value, FugueError> {
        self.request_json(self.quirks.login_probe(), &[]).await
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

        let method = quirks::method_name(self.quirks, endpoint);
        format!("{}/rest/{method}?{query}", self.base_url)
    }

    /// Make a request to the backend and parse the JSON response.
    /// Returns the inner subsonic-response object.
    pub async fn request_json(
        &self,
        endpoint: &str,
        extra_params: &[(&str, &str)],
    ) -> Result<Value, FugueError> {
        let planned = quirks::plan_call(self.quirks, endpoint, extra_params);
        if let Some(local) = planned.local {
            debug!(
                "backend {} method {} is not implemented upstream; returning an empty result",
                self.name, endpoint
            );
            return Ok(local);
        }
        debug!(
            "request_json endpoint={} upstream={} backend={}",
            endpoint, planned.endpoint, self.name
        );
        let body = self.send_json(&planned.endpoint, &planned.params).await?;
        let mut inner = self.unwrap_subsonic(endpoint, body)?;
        quirks::normalize_payload(self.quirks, endpoint, &mut inner);
        Ok(quirks::reshape(planned.reshape, inner))
    }

    async fn send_json(
        &self,
        endpoint: &str,
        params: &[(String, String)],
    ) -> Result<Value, FugueError> {
        let refs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let url = self.build_url(endpoint, &refs);

        let resp = self.http.get(&url).send().await.map_err(|e| {
            error!("backend {} request failed: {}", self.name, e);
            FugueError::Backend(format!("{}: {e}", self.name))
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            error!("backend {} returned HTTP {}", self.name, status);
            if self.quirks.is_bandcamp() && status.as_u16() == 500 {
                return Err(FugueError::Backend(format!(
                    "{}: HTTP 500 (Bandcamp uses this for a bad Subsonic login; ping still returns ok)",
                    self.name
                )));
            }
            return Err(FugueError::Backend(format!(
                "{}: HTTP {}",
                self.name, status
            )));
        }

        resp.json::<Value>().await.map_err(|e| {
            error!("backend {} JSON parse error: {}", self.name, e);
            FugueError::Backend(format!("{}: parse error: {e}", self.name))
        })
    }

    fn unwrap_subsonic(&self, endpoint: &str, json: Value) -> Result<Value, FugueError> {
        if let Some(message) = quirks::private_api_error(&json) {
            error!(
                "backend {} method {} never reached Subsonic: {}",
                self.name, endpoint, message
            );
            return Err(FugueError::Backend(format!("{}: {message}", self.name)));
        }

        let inner = json.get("subsonic-response").cloned().unwrap_or(json);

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

        Ok(inner)
    }

    /// Make a request to the backend and return the raw response for streaming.
    pub async fn request_stream(
        &self,
        endpoint: &str,
        extra_params: &[(&str, &str)],
    ) -> Result<reqwest::Response, FugueError> {
        self.request_stream_range(endpoint, extra_params, None)
            .await
    }

    pub async fn request_stream_range(
        &self,
        endpoint: &str,
        extra_params: &[(&str, &str)],
        range: Option<&str>,
    ) -> Result<reqwest::Response, FugueError> {
        let PlannedCall {
            endpoint: upstream, ..
        } = quirks::plan_call(self.quirks, endpoint, extra_params);
        let url = self.build_url(&upstream, extra_params);
        debug!(
            "request_stream endpoint={} upstream={} backend={}",
            endpoint, upstream, self.name
        );

        let mut request = self.http.get(&url);
        if let Some(range) = range {
            request = request.header(reqwest::header::RANGE, range);
        }

        let resp = request.send().await.map_err(|e| {
            error!("backend {} stream request failed: {}", self.name, e);
            FugueError::Backend(format!("{}: {e}", self.name))
        })?;

        let resp = self.follow_redirect(resp, range).await?;

        if !resp.status().is_success() {
            let id = extra_params
                .iter()
                .find(|(key, _)| *key == "id")
                .map(|(_, value)| *value)
                .unwrap_or("");
            error!(
                "backend {} stream id={} returned HTTP {}",
                self.name,
                id,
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

    async fn follow_redirect(
        &self,
        resp: reqwest::Response,
        range: Option<&str>,
    ) -> Result<reqwest::Response, FugueError> {
        if !self.quirks.is_bandcamp() || !resp.status().is_redirection() {
            return Ok(resp);
        }

        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| {
                FugueError::Backend(format!("{}: redirect with no Location", self.name))
            })?;

        let host = reqwest::Url::parse(&location)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| "unknown".into());
        debug!("backend {} streaming redirect to {}", self.name, host);

        let mut follow = self.http.get(location);
        if let Some(range) = range {
            follow = follow.header(reqwest::header::RANGE, range);
        }
        follow.send().await.map_err(|e| {
            error!("backend {} redirect failed: {}", self.name, e);
            FugueError::Backend(format!("{}: redirect: {e}", self.name))
        })
    }
}
