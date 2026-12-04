use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use sqlx;
use tracing::{debug, warn};

use crate::cache::db as cache_db;
use crate::dedup::resolver;
use crate::error::FugueError;
use crate::id::is_dedup_id;
use crate::proxy::backend::BackendClient;
use crate::proxy::router::route_to_backend;
use crate::proxy::stream::proxy_stream;
use crate::social::bandwidth;
use crate::social::collab_playlist;
use crate::state::AppState;
use crate::subsonic::auth::AuthenticatedUser;
use crate::subsonic::params::SubsonicParams;

/// Build the params vec for a stream/download/coverArt request.
fn build_stream_params<'a>(
    original_id: &'a str,
    extra: &'a [(String, String)],
) -> Vec<(&'a str, &'a str)> {
    let mut params = vec![("id", original_id)];
    for (k, v) in extra {
        params.push((k.as_str(), v.as_str()));
    }
    params
}

/// Stream with fallback: for dedup IDs, try sources in health-adjusted score order.
/// If the best source fails to stream, try the next one.
fn range_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

async fn stream_with_fallback(
    state: &AppState,
    id: &str,
    endpoint: &str,
    extra: &[(String, String)],
    range: Option<&str>,
) -> Result<Response, FugueError> {
    // Check if this is a remote track (from a friend's collaborative playlist)
    if let Some((owner_node, remote_track_id)) = collab_playlist::decode_remote_track_id(id) {
        let my_node = state.node_id().unwrap_or_default();
        if owner_node == my_node {
            // Track is ours — stream directly from our backend
            debug!("stream collab track (ours) track={}", remote_track_id);
            let (backend, original_id) = route_to_backend(state, &remote_track_id)?;
            let params = build_stream_params(&original_id, extra);
            return proxy_stream(backend, endpoint, &params, range).await;
        }
        debug!(
            "stream remote {} from node={} track={}",
            endpoint, owner_node, remote_track_id
        );
        return stream_from_friend(state, &owner_node, &remote_track_id, endpoint).await;
    }

    if is_dedup_id(id) {
        debug!("stream resolving dedup id={}", id);

        let mut sources = resolver::resolve_best_sources(state.db(), id).await?;
        if sources.is_empty() {
            return Err(FugueError::NotFound("No sources for dedup track".into()));
        }

        // Sort by health-adjusted score: unavailable backends last, then by score - latency penalty
        sources.sort_by(|a, b| {
            let a_health = state.health().get(a.backend_idx);
            let b_health = state.health().get(b.backend_idx);

            match (a_health.available, b_health.available) {
                (true, false) => return std::cmp::Ordering::Less,
                (false, true) => return std::cmp::Ordering::Greater,
                _ => {}
            }

            let a_adjusted = a.score - (a_health.latency_ms as f64 * 0.1);
            let b_adjusted = b.score - (b_health.latency_ms as f64 * 0.1);
            b_adjusted
                .partial_cmp(&a_adjusted)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Try each source, fall back on stream failure
        let mut last_err = None;
        for source in &sources {
            let Ok((backend, original_id)) = route_to_backend(state, &source.namespaced_id) else {
                continue;
            };

            let health = state.health().get(backend.index);
            debug!(
                "stream dedup trying backend={} score={:.0} latency={}ms available={}",
                backend.name, source.score, health.latency_ms, health.available
            );

            let suffix = cache_db::track_suffix(state.db(), &source.namespaced_id).await;
            match proxy_stream_prefer_file(
                backend,
                endpoint,
                &original_id,
                extra,
                range,
                suffix.as_deref(),
            )
            .await
            {
                Ok(resp) => return Ok(resp),
                Err(e) => {
                    warn!(
                        "stream dedup backend={} failed, trying next: {}",
                        backend.name, e
                    );
                    last_err = Some(e);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| FugueError::NotFound("All dedup sources failed".into())))
    } else {
        // Regular ID — try direct route first
        let (backend, original_id) = route_to_backend(state, id)?;
        debug!("stream id={} -> backend={}", id, backend.name);
        let suffix = cache_db::track_suffix(state.db(), id).await;
        match proxy_stream_prefer_file(
            backend,
            endpoint,
            &original_id,
            extra,
            range,
            suffix.as_deref(),
        )
        .await
        {
            Ok(resp) => Ok(resp),
            Err(e) => {
                // Primary backend failed — check if this track has dedup siblings
                warn!(
                    "stream backend={} failed: {}, checking dedup fallback",
                    backend.name, e
                );

                if let Ok(Some(dedup_members)) = find_dedup_siblings(state, id).await {
                    for sibling_id in &dedup_members {
                        if sibling_id == id {
                            continue;
                        }
                        let Ok((sib_backend, sib_original_id)) =
                            route_to_backend(state, sibling_id)
                        else {
                            continue;
                        };
                        if !state.health().is_available(sib_backend.index) {
                            debug!(
                                "stream dedup fallback skipping unavailable backend={}",
                                sib_backend.name
                            );
                            continue;
                        }
                        debug!("stream dedup fallback trying backend={}", sib_backend.name);
                        let suffix = cache_db::track_suffix(state.db(), sibling_id).await;
                        match proxy_stream_prefer_file(
                            sib_backend,
                            endpoint,
                            &sib_original_id,
                            extra,
                            range,
                            suffix.as_deref(),
                        )
                        .await
                        {
                            Ok(resp) => return Ok(resp),
                            Err(e2) => {
                                warn!(
                                    "stream dedup fallback backend={} also failed: {}",
                                    sib_backend.name, e2
                                );
                            }
                        }
                    }
                }

                Err(e)
            }
        }
    }
}

/// How one `stream` call is sent to Subfin.
///
/// Subfin byte-seeks only the original file (`PhysicalFile`). A `format`,
/// `maxBitRate`, or `timeOffset` turns the request into a Jellyfin transcode,
/// and Jellyfin ignores `Range` on that transcode (200 from the start, or
/// 416). OpenSubsonic seeking of a transcode is `timeOffset`.
struct StreamPlan {
    extra: Vec<(String, String)>,
    range: Option<String>,
    /// Transcode returned 200 for a `Range`. Try the file and use it when
    /// that answer is a real partial response.
    retry_file_when_range_ignored: bool,
    file_extra: Vec<(String, String)>,
    /// The transcode request failed. Try the file. A positioned `timeOffset`
    /// seek never takes this path: replaying the start of the file is what
    /// made seeking look broken.
    fallback_to_file: bool,
    file_range: Option<String>,
}

fn plan_stream(
    extra: &[(String, String)],
    range: Option<&str>,
    suffix: Option<&str>,
) -> StreamPlan {
    let file_extra = strip_transcode(extra);
    let range_owned = range.map(str::to_string);
    let offset = positive_time_offset(extra);

    // The client asked for a codec this file already is, and did not ask to
    // shrink it. Subfin would transcode anyway, which disables byte seeking.
    // Serve the file. A `timeOffset` without a `Range` is still forwarded:
    // that is a real seek, and Subfin starts the transcode at that time.
    if codec_matches(suffix, param(extra, "format").as_deref()) && !positive_max_bit_rate(extra) {
        let mut direct = file_extra.clone();
        if range.is_none() {
            if let Some(value) = param(extra, "timeOffset") {
                direct.push(("timeOffset".into(), value));
            }
        }
        return StreamPlan {
            extra: direct,
            range: range_owned,
            retry_file_when_range_ignored: false,
            file_extra,
            fallback_to_file: false,
            file_range: None,
        };
    }

    if offset > 0 {
        return StreamPlan {
            extra: extra.to_vec(),
            range: None,
            retry_file_when_range_ignored: false,
            file_extra,
            fallback_to_file: false,
            file_range: None,
        };
    }

    let transcode = asks_for_transcode(extra);
    StreamPlan {
        extra: extra.to_vec(),
        range: range_owned.clone(),
        retry_file_when_range_ignored: transcode && range.is_some(),
        file_extra,
        fallback_to_file: transcode,
        file_range: range_owned,
    }
}

/// Subfin turns `format` / `maxBitRate` into a Jellyfin transcode and forwards
/// that call's HTTP status. A 404 there is often the transcode, not the file.
async fn proxy_stream_prefer_file(
    backend: &BackendClient,
    endpoint: &str,
    original_id: &str,
    extra: &[(String, String)],
    range: Option<&str>,
    file_suffix: Option<&str>,
) -> Result<Response, FugueError> {
    if endpoint != "stream" {
        let params = build_stream_params(original_id, extra);
        return proxy_stream(backend, endpoint, &params, range).await;
    }

    let plan = plan_stream(extra, range, file_suffix);
    debug!(
        "stream plan backend={} id={} range={} time_seek={} file_suffix={:?}",
        backend.name,
        original_id,
        plan.range.is_some(),
        param(&plan.extra, "timeOffset").is_some(),
        file_suffix
    );
    let params = build_stream_params(original_id, &plan.extra);
    match proxy_stream(backend, endpoint, &params, plan.range.as_deref()).await {
        Ok(resp) if plan.retry_file_when_range_ignored && range_ignored(&resp) => {
            warn!(
                "stream backend={} id={} ignored Range on a transcode; trying the original file",
                backend.name, original_id
            );
            let file_params = build_stream_params(original_id, &plan.file_extra);
            match proxy_stream(backend, endpoint, &file_params, plan.file_range.as_deref()).await {
                Ok(file_resp) if !range_ignored(&file_resp) => Ok(file_resp),
                Ok(_) => Ok(resp),
                Err(err) => {
                    debug!(
                        "stream backend={} original-file range retry failed: {}",
                        backend.name, err
                    );
                    Ok(resp)
                }
            }
        }
        Ok(resp) => Ok(resp),
        Err(err) if plan.fallback_to_file => {
            warn!(
                "stream backend={} id={} failed ({}); retrying the original file",
                backend.name, original_id, err
            );
            let file_params = build_stream_params(original_id, &plan.file_extra);
            proxy_stream(backend, endpoint, &file_params, plan.file_range.as_deref()).await
        }
        Err(err) => Err(err),
    }
}

fn range_ignored(resp: &Response) -> bool {
    resp.status() == axum::http::StatusCode::OK
        && !resp
            .headers()
            .contains_key(axum::http::header::CONTENT_RANGE)
}

fn strip_transcode(extra: &[(String, String)]) -> Vec<(String, String)> {
    extra
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "format" | "maxBitRate" | "timeOffset"))
        .cloned()
        .collect()
}

fn param(extra: &[(String, String)], key: &str) -> Option<String> {
    extra
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
}

fn positive_time_offset(extra: &[(String, String)]) -> u64 {
    param(extra, "timeOffset")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

fn positive_max_bit_rate(extra: &[(String, String)]) -> bool {
    param(extra, "maxBitRate")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
        > 0
}

/// Empty or `raw` format means "the file". Otherwise the suffix has to be the
/// codec the client asked for (`m4a` counts as `aac`).
fn codec_matches(suffix: Option<&str>, format: Option<&str>) -> bool {
    let Some(format) = format.filter(|value| !value.is_empty() && *value != "raw") else {
        return true;
    };
    let Some(suffix) = suffix else {
        return false;
    };
    let suffix = suffix.trim().trim_start_matches('.').to_ascii_lowercase();
    let format = format.to_ascii_lowercase();
    suffix == format
        || matches!(
            (suffix.as_str(), format.as_str()),
            ("m4a", "aac") | ("mp4", "aac") | ("oga", "ogg")
        )
}

fn asks_for_transcode(extra: &[(String, String)]) -> bool {
    extra.iter().any(|(key, value)| {
        matches!(key.as_str(), "format" | "maxBitRate" | "timeOffset")
            && !value.is_empty()
            && value != "raw"
            && value != "0"
    })
}

/// Find all sibling namespaced IDs for a track that belongs to a dedup group.
async fn find_dedup_siblings(
    state: &AppState,
    namespaced_id: &str,
) -> Result<Option<Vec<String>>, FugueError> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT dm2.namespaced_id FROM dedup_members dm1
         JOIN dedup_members dm2 ON dm2.fingerprint = dm1.fingerprint
         WHERE dm1.namespaced_id = ?
         ORDER BY dm2.score DESC",
    )
    .bind(namespaced_id)
    .fetch_all(state.db())
    .await?;

    if rows.len() <= 1 {
        return Ok(None);
    }

    Ok(Some(rows.into_iter().map(|(id,)| id).collect()))
}

pub async fn stream(
    _auth: AuthenticatedUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    params: SubsonicParams,
) -> Result<Response, FugueError> {
    let id = params.raw.get("id").ok_or_else(|| FugueError::Subsonic {
        code: 10,
        message: "Missing required parameter: id".into(),
    })?;

    let mut extra = Vec::new();
    if let Some(v) = params.raw.get("maxBitRate") {
        extra.push(("maxBitRate".into(), v.clone()));
    }
    if let Some(v) = params.raw.get("format") {
        extra.push(("format".into(), v.clone()));
    }
    if let Some(v) = params.raw.get("timeOffset") {
        extra.push(("timeOffset".into(), v.clone()));
    }
    if let Some(v) = params.raw.get("estimatedContentLength") {
        extra.push(("estimatedContentLength".into(), v.clone()));
    }

    let range = range_header(&headers);
    stream_with_fallback(&state, id, "stream", &extra, range.as_deref()).await
}

pub async fn download(
    _auth: AuthenticatedUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    params: SubsonicParams,
) -> Result<Response, FugueError> {
    let id = params.raw.get("id").ok_or_else(|| FugueError::Subsonic {
        code: 10,
        message: "Missing required parameter: id".into(),
    })?;

    let range = range_header(&headers);
    stream_with_fallback(&state, id, "download", &[], range.as_deref()).await
}

pub async fn get_cover_art(
    _auth: AuthenticatedUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    params: SubsonicParams,
) -> Result<Response, FugueError> {
    let id = params.raw.get("id").ok_or_else(|| FugueError::Subsonic {
        code: 10,
        message: "Missing required parameter: id".into(),
    })?;

    let mut extra = Vec::new();
    if let Some(v) = params.raw.get("size") {
        extra.push(("size".into(), v.clone()));
    }

    let range = range_header(&headers);
    stream_with_fallback(&state, id, "getCoverArt", &extra, range.as_deref()).await
}

/// Stream a track from a friend's Fugue node via Iroh QUIC.
async fn stream_from_friend(
    state: &AppState,
    owner_node: &str,
    track_id: &str,
    endpoint_type: &str,
) -> Result<Response, FugueError> {
    let endpoint = state.iroh().ok_or_else(|| {
        FugueError::Internal("Social not enabled — cannot stream from friend".into())
    })?;

    debug!(
        "stream_from_friend connecting to {} for track {}",
        owner_node, track_id
    );

    // Look up the friend's ticket to get their full address (relay + direct IPs)
    let friend = crate::social::friends::list_friends(state.db())
        .await?
        .into_iter()
        .find(|f| f.public_key == owner_node);

    let addr = if let Some(f) = friend {
        match crate::social::node::parse_ticket(&f.ticket) {
            Ok(addr) => {
                // Register address so endpoint knows how to reach them
                let memory_lookup = iroh::address_lookup::MemoryLookup::default();
                memory_lookup.add_endpoint_info(addr.clone());
                endpoint.address_lookup().add(memory_lookup);
                debug!(
                    "stream_from_friend registered friend address with {} addrs",
                    addr.addrs.len()
                );
                addr
            }
            Err(_) => {
                let node_id: iroh::PublicKey = owner_node.parse().map_err(|_| {
                    FugueError::Internal(format!("Invalid friend node ID: {owner_node}"))
                })?;
                iroh_base::EndpointAddr {
                    id: node_id,
                    addrs: Default::default(),
                }
            }
        }
    } else {
        let node_id: iroh::PublicKey = owner_node
            .parse()
            .map_err(|_| FugueError::Internal(format!("Invalid friend node ID: {owner_node}")))?;
        iroh_base::EndpointAddr {
            id: node_id,
            addrs: Default::default(),
        }
    };

    debug!("stream_from_friend attempting QUIC connect...");

    let conn = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        endpoint.connect(addr, crate::social::node::FUGUE_ALPN),
    )
    .await
    .map_err(|_| FugueError::Backend("Connect to friend timed out after 10s".into()))?
    .map_err(|e| FugueError::Backend(format!("Cannot connect to friend: {e}")))?;

    debug!("stream_from_friend connected, opening stream...");

    let (mut send, recv) = conn
        .open_bi()
        .await
        .map_err(|e| FugueError::Backend(format!("Cannot open stream to friend: {e}")))?;

    let request = if endpoint_type == "getCoverArt" {
        debug!("stream_from_friend sending StreamCoverArt request...");
        crate::social::protocol::RequestMessage::StreamCoverArt {
            track_id: track_id.to_string(),
        }
    } else {
        // Select quality based on measured bandwidth + config
        let measured_kbps = state.bandwidth().effective_kbps(owner_node);
        let streaming_config = &state.config().social.streaming;
        let (max_bitrate, format) = bandwidth::select_quality(
            measured_kbps,
            0, // sender cap is applied on sender side
            "raw",
            streaming_config.preferred_bitrate,
            &streaming_config.preferred_format,
        );

        let br = max_bitrate.unwrap_or(0);
        let fmt = format.unwrap_or_default();
        debug!(
            "stream_from_friend quality: measured={}kbps -> maxBitRate={} format={}",
            measured_kbps, br, fmt
        );

        crate::social::protocol::RequestMessage::StreamTrack {
            track_id: track_id.to_string(),
            max_bitrate: br,
            format: fmt,
        }
    };
    let request_bytes = serde_json::to_vec(&request)
        .map_err(|e| FugueError::Internal(format!("serialize request: {e}")))?;
    send.write_all(&request_bytes)
        .await
        .map_err(|e| FugueError::Backend(format!("write to friend: {e}")))?;
    send.finish()
        .map_err(|e| FugueError::Backend(format!("finish send: {e}")))?;

    debug!("stream_from_friend streaming audio from friend...");

    // Stream the QUIC recv directly to the client as a chunked response.
    // Track bytes and time for passive bandwidth measurement.
    let bw_tracker = state.bandwidth().clone();
    let peer_id = owner_node.to_string();
    let start_time = std::time::Instant::now();
    let bytes_counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let bytes_counter_clone = bytes_counter.clone();

    let stream = futures::stream::unfold(
        (recv, bw_tracker, peer_id, start_time, bytes_counter_clone),
        |(mut recv, tracker, peer_id, start, counter)| async move {
            let mut buf = vec![0u8; 64 * 1024];
            match recv.read(&mut buf).await {
                Ok(Some(n)) => {
                    buf.truncate(n);
                    counter.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                    Some((
                        Ok::<_, std::io::Error>(bytes::Bytes::from(buf)),
                        (recv, tracker, peer_id, start, counter),
                    ))
                }
                Ok(None) => {
                    // Stream complete — update bandwidth measurement
                    let total = counter.load(std::sync::atomic::Ordering::Relaxed);
                    let elapsed = start.elapsed();
                    if total > 0 && elapsed.as_millis() > 0 {
                        tracker.update_from_stream(&peer_id, total, elapsed);
                    }
                    None
                }
                Err(_) => {
                    // Also measure on error
                    let total = counter.load(std::sync::atomic::Ordering::Relaxed);
                    let elapsed = start.elapsed();
                    if total > 0 && elapsed.as_millis() > 0 {
                        tracker.update_from_stream(&peer_id, total, elapsed);
                    }
                    None
                }
            }
        },
    );

    let body = axum::body::Body::from_stream(stream);

    let content_type = if endpoint_type == "getCoverArt" {
        "image/jpeg"
    } else {
        "audio/mpeg"
    };

    Ok(axum::response::Response::builder()
        .header("content-type", content_type)
        .body(body)
        .map_err(|e| FugueError::Internal(format!("build response: {e}")))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn time_offset_seek_is_not_rewound_to_the_start_of_the_file() {
        let extra = pairs(&[("format", "mp3"), ("timeOffset", "90")]);
        let plan = plan_stream(&extra, Some("bytes=0-"), Some("flac"));
        assert!(plan.range.is_none());
        assert!(!plan.fallback_to_file);
        assert_eq!(param(&plan.extra, "timeOffset").as_deref(), Some("90"));
        assert_eq!(param(&plan.extra, "format").as_deref(), Some("mp3"));
    }

    #[test]
    fn same_codec_range_seeks_the_file_instead_of_a_transcode() {
        let extra = pairs(&[("format", "mp3"), ("timeOffset", "90")]);
        let plan = plan_stream(&extra, Some("bytes=1000-"), Some("mp3"));
        assert_eq!(plan.range.as_deref(), Some("bytes=1000-"));
        assert!(param(&plan.extra, "format").is_none());
        assert!(param(&plan.extra, "timeOffset").is_none());
        assert!(!plan.fallback_to_file);
    }

    #[test]
    fn same_codec_without_a_range_keeps_a_time_seek() {
        let extra = pairs(&[("format", "mp3"), ("timeOffset", "40")]);
        let plan = plan_stream(&extra, None, Some(".mp3"));
        assert!(plan.range.is_none());
        assert!(param(&plan.extra, "format").is_none());
        assert_eq!(param(&plan.extra, "timeOffset").as_deref(), Some("40"));
    }

    #[test]
    fn a_smaller_bitrate_stays_a_transcode() {
        let extra = pairs(&[("format", "mp3"), ("maxBitRate", "128")]);
        let plan = plan_stream(&extra, None, Some("mp3"));
        assert_eq!(param(&plan.extra, "format").as_deref(), Some("mp3"));
        assert_eq!(param(&plan.extra, "maxBitRate").as_deref(), Some("128"));
        assert!(plan.fallback_to_file);
    }

    #[test]
    fn ignored_transcode_range_retries_the_file() {
        let extra = pairs(&[("format", "mp3")]);
        let plan = plan_stream(&extra, Some("bytes=500-"), Some("flac"));
        assert!(plan.retry_file_when_range_ignored);
        assert!(param(&plan.file_extra, "format").is_none());
        assert_eq!(plan.file_range.as_deref(), Some("bytes=500-"));
    }
}
