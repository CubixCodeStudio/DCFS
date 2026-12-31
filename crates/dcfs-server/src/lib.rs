//! DCFS HTTP server.
//!
//! The router is built from an [`AppState`] holding trait objects, so the same
//! routes run against the in-memory backends in tests and against PostgreSQL in
//! production.

pub mod auth;
pub mod config;
pub mod dav;
pub mod error;
pub mod gc;
pub mod handlers;
pub mod locators;
pub mod state;

use axum::{
    extract::{DefaultBodyLimit, State},
    middleware,
    routing::{any, delete, get, patch, post, put},
    Router,
};
use dcfs_db::{MemoryMetadataRepository, MetadataRepository};
use dcfs_objectstore::{memory::MemoryObjectStore, ObjectStore};
use std::sync::Arc;
use std::time::Duration;

/// How long a lookup or a listing may take before the client is told to retry.
///
/// Shorter than the FUSE client's own limit, so it hears an answer.
const METADATA_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Answer 503 to a metadata read that is taking too long.
///
/// A database connection whose link dropped mid-query has nothing in flight to
/// time out, so the query waits forever and the client with it. Dropping the
/// handler hands the connection back to the pool, whose check on return either
/// revives it or discards it. Only reads: a cut-off write may have happened.
/// Contents are left alone too, since fetching them from Discord can take long.
async fn limit_metadata_reads(
    State(limit): State<Duration>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    let path = request.uri().path();
    if request.method() != axum::http::Method::GET
        || path.ends_with("/data")
        || path.starts_with("/api/v1/objects/")
    {
        return next.run(request).await;
    }
    let path = path.to_string();
    match tokio::time::timeout(limit, next.run(request)).await {
        Ok(response) => response,
        Err(_) => {
            tracing::warn!("{path} gave no answer within {limit:?}");
            axum::response::IntoResponse::into_response(axum::http::StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

pub use error::AppError;
pub use state::AppState;

/// Build the Axum router with all routes.
///
/// Hands a request to the WebDAV handler and puts its response back into
/// axum's shape.
async fn serve_dav(
    State(handler): State<dav_server::DavHandler>,
    request: axum::extract::Request,
) -> axum::response::Response {
    let (parts, body) = handler.handle(request).await.into_parts();
    axum::response::Response::from_parts(parts, axum::body::Body::new(body))
}

/// Health endpoints sit outside the auth layer so a probe does not need the
/// token; everything under `/api` requires it.
pub fn build_router(state: AppState) -> Router {
    let api = api_routes(state.clone())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_token,
        ))
        // Outermost, because checking a session token reads the database too.
        .layer(middleware::from_fn_with_state(
            METADATA_READ_TIMEOUT,
            limit_metadata_reads,
        ));

    // Minting and revoking credentials needs the bootstrap token, so a leaked
    // session cannot extend or replace itself.
    let sessions = Router::new()
        .route("/api/v1/sessions", post(handlers::sessions::create_session))
        .route(
            "/api/v1/sessions/:id",
            delete(handlers::sessions::revoke_session),
        )
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_bootstrap_token,
        ));

    // WebDAV, behind the same token as everything else. A desktop client
    // sends it as a Basic password; the API's own clients keep using Bearer.
    let dav_handler = dav_server::DavHandler::builder()
        .filesystem(dav::DcfsFs::new(state.clone()))
        .strip_prefix("/dav")
        .locksystem(dav_server::memls::MemLs::new())
        .build_handler();
    let dav = Router::new()
        .route("/dav", any(serve_dav))
        .route("/dav/*rest", any(serve_dav))
        .layer(DefaultBodyLimit::max(MAX_WRITE_BYTES))
        .with_state(dav_handler)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_token,
        ));

    // The browser UI and signing into it: no token needed to ask for the page
    // or to present one, and everything it then calls is behind the same auth
    // as any other client.
    let ui = Router::new()
        .route("/ui", get(handlers::ui::page))
        .route("/ui/login", post(handlers::ui::login))
        .route("/ui/logout", post(handlers::ui::logout))
        .with_state(state.clone());

    Router::new()
        .merge(ui)
        .merge(dav)
        .route("/health", get(handlers::health::health_check))
        .route("/health/ready", get(handlers::health::readiness_check))
        .merge(sessions)
        .merge(api)
}

fn api_routes(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/fs", get(handlers::nodes::get_fs_info))
        // Node endpoints
        .route("/api/v1/nodes/root", get(handlers::nodes::get_root))
        .route("/api/v1/nodes/:id", get(handlers::nodes::get_node))
        .route("/api/v1/nodes/:id", delete(handlers::nodes::delete_node))
        .route("/api/v1/nodes/:id", patch(handlers::nodes::patch_node))
        .route(
            "/api/v1/nodes/:id/rename",
            post(handlers::nodes::rename_node),
        )
        .route(
            "/api/v1/nodes/:id/publish",
            post(handlers::nodes::publish_node),
        )
        .route(
            "/api/v1/nodes/:id/children",
            get(handlers::nodes::list_children),
        )
        .route(
            "/api/v1/nodes/:id/children/:name",
            get(handlers::nodes::lookup_child),
        )
        .route("/api/v1/nodes", post(handlers::nodes::create_node))
        .route("/api/v1/nodes/resolve", get(handlers::nodes::resolve_path))
        // File data: the FUSE client reads and writes plain bytes here and
        // never handles a chunk, an object id or a key.
        .route("/api/v1/nodes/:id/data", get(handlers::data::read_data))
        .route(
            "/api/v1/nodes/:id/data",
            // The kernel can hand FUSE writes far larger than axum's 2 MiB
            // default, and a rejected body surfaces as an unexplained EIO.
            put(handlers::data::write_data).layer(DefaultBodyLimit::max(MAX_WRITE_BYTES)),
        )
        .route("/api/v1/nodes/:id/sync", post(handlers::data::sync_node))
        // Version endpoints
        .route(
            "/api/v1/versions/stage",
            post(handlers::versions::stage_version),
        )
        .route(
            "/api/v1/versions/:version_id/chunks",
            post(handlers::versions::upload_chunk).layer(DefaultBodyLimit::max(MAX_WRITE_BYTES)),
        )
        .route(
            "/api/v1/versions/:version_id/chunks",
            get(handlers::versions::list_chunks),
        )
        .route(
            "/api/v1/versions/:version_id/commit",
            post(handlers::versions::commit_version),
        )
        .route(
            "/api/v1/versions/:version_id",
            get(handlers::versions::get_version),
        )
        // Object endpoints
        .route("/api/v1/objects/:id", get(handlers::objects::get_object))
        .with_state(state)
}

/// Largest body accepted on the byte-write and chunk-upload routes.
pub const MAX_WRITE_BYTES: usize = 64 * 1024 * 1024;

/// Chunk size used by [`create_server`]: small enough that tests cross chunk
/// boundaries without moving megabytes around.
pub const TEST_CHUNK_SIZE: u64 = 64;

/// Build a router backed by in-memory storage and a fixed key.
///
/// Development and tests only: the key is a constant, so nothing it seals is
/// confidential.
pub fn create_server() -> Router {
    let repo: Arc<dyn MetadataRepository> = Arc::new(MemoryMetadataRepository::new());
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryObjectStore::new());
    build_router(AppState::new(repo, store, [0x42; 32], TEST_CHUNK_SIZE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    #[tokio::test]
    async fn only_a_metadata_read_is_cut_off() {
        let slow = || async { tokio::time::sleep(Duration::from_millis(300)).await };
        let app = Router::new()
            .route("/api/v1/nodes/:id/children", get(slow).post(slow))
            .route("/api/v1/nodes/:id/data", get(slow))
            .route("/api/v1/objects/:id", get(slow))
            .layer(middleware::from_fn_with_state(
                Duration::from_millis(20),
                limit_metadata_reads,
            ));
        for (method, path, expected) in [
            (
                "GET",
                "/api/v1/nodes/1/children",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            ("POST", "/api/v1/nodes/1/children", StatusCode::OK),
            ("GET", "/api/v1/nodes/1/data", StatusCode::OK),
            ("GET", "/api/v1/objects/1", StatusCode::OK),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .body(axum::body::Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected, "{method} {path}");
        }
    }
}
