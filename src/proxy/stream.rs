use axum::body::Body;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use futures::TryStreamExt;
use tracing::debug;

use crate::error::FugueError;
use crate::proxy::backend::BackendClient;

/// Proxy a binary stream (audio, cover art) from a backend to the client.
pub async fn proxy_stream(
    backend: &BackendClient,
    endpoint: &str,
    params: &[(&str, &str)],
    range: Option<&str>,
) -> Result<Response, FugueError> {
    debug!(
        "proxy_stream endpoint={} backend={}",
        endpoint, backend.name
    );
    let resp = backend
        .request_stream_range(endpoint, params, range)
        .await?;

    let status = resp.status();
    let mut builder = Response::builder().status(status);

    // Forward relevant headers. A ranged response is 206 with Content-Range;
    // clients seek by seeing that status, not a 200 of the whole file.
    let mut sized = false;
    let mut advertised_ranges = false;
    if let Some(ct) = resp.headers().get(header::CONTENT_TYPE) {
        debug!("proxy_stream content_type={:?}", ct);
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    if let Some(cl) = resp.headers().get(header::CONTENT_LENGTH) {
        sized = true;
        builder = builder.header(header::CONTENT_LENGTH, cl);
    }
    if let Some(cr) = resp.headers().get(header::CONTENT_RANGE) {
        builder = builder.header(header::CONTENT_RANGE, cr);
    }
    if let Some(cd) = resp.headers().get(header::CONTENT_DISPOSITION) {
        builder = builder.header(header::CONTENT_DISPOSITION, cd);
    } else if endpoint == "download" {
        builder = builder.header(header::CONTENT_DISPOSITION, "attachment");
    }
    if let Some(ar) = resp.headers().get(header::ACCEPT_RANGES) {
        advertised_ranges = true;
        builder = builder.header(header::ACCEPT_RANGES, ar);
    } else if sized && (status.as_u16() == 200 || status.as_u16() == 206) {
        // A sized file can be seeked. Say so when the backend forgot to.
        advertised_ranges = true;
        builder = builder.header(header::ACCEPT_RANGES, "bytes");
    }
    debug!(
        "proxy_stream status={} ranged={} accept_ranges={} content_range={}",
        status.as_u16(),
        range.is_some(),
        advertised_ranges,
        resp.headers().contains_key(header::CONTENT_RANGE)
    );

    let stream = resp
        .bytes_stream()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e));

    let body = Body::from_stream(stream);

    builder
        .body(body)
        .map_err(|e| FugueError::Internal(e.to_string()))
        .map(|r| r.into_response())
}
