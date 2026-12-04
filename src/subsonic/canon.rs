use serde_json::Value;

use crate::cache::db as cache_db;
use crate::state::AppState;
use crate::subsonic::models::canonicalize_artist_fields;

/// Rewrite artist credits in a Subsonic payload to the one label shared by
/// both libraries. A missing cache leaves the payload unchanged.
pub async fn apply(state: &AppState, value: &mut Value) {
    let Ok(canon) = cache_db::canonical_artist_map(state.db()).await else {
        return;
    };
    if canon.is_empty() {
        return;
    }
    canonicalize_artist_fields(value, &canon);
}
