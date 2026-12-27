//! Error handling for the server.

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use dcfs_db::RepositoryError;
use dcfs_objectstore::ObjectStoreError;
use dcfs_protocol::{ApiError, ErrorCode};
use tracing::error;

/// Application error type that maps to HTTP responses.
pub struct AppError {
    status: StatusCode,
    error: ApiError,
}

impl AppError {
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            error: ApiError::new(ErrorCode::NotFound, message),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error: ApiError::new(ErrorCode::InvalidRequest, message),
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            error: ApiError::new(ErrorCode::Conflict, message),
        }
    }

    /// A directory still has children. POSIX wants ENOTEMPTY here, which the
    /// client can only produce from a code of its own.
    pub fn directory_not_empty() -> Self {
        Self {
            status: StatusCode::CONFLICT,
            error: ApiError::new(ErrorCode::DirectoryNotEmpty, "directory is not empty"),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            error: ApiError::new(ErrorCode::BackendUnavailable, message),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if self.status.is_server_error() {
            error!(
                status = %self.status,
                error_code = ?self.error.code,
                message = %self.error.message,
                "Server error"
            );
        }

        (self.status, Json(self.error)).into_response()
    }
}

impl From<RepositoryError> for AppError {
    fn from(err: RepositoryError) -> Self {
        match err {
            RepositoryError::NotFound => Self::not_found("resource not found"),
            RepositoryError::AlreadyExists => Self::conflict("resource already exists"),
            RepositoryError::Conflict => Self::conflict("optimistic concurrency conflict"),
            RepositoryError::DirectoryNotEmpty => Self::directory_not_empty(),
            // Backend detail can carry the DSN or schema internals: log it, return a
            // generic message to the caller.
            RepositoryError::Database(msg) => {
                error!(detail = %msg, "repository backend error");
                Self::internal("backend unavailable")
            }
        }
    }
}

impl From<ObjectStoreError> for AppError {
    fn from(err: ObjectStoreError) -> Self {
        match err {
            ObjectStoreError::NotFound(_) => Self::not_found("object not found"),
            ObjectStoreError::AlreadyExists(_) => Self::conflict("object already exists"),
            ObjectStoreError::Retained(_) => Self::internal("backend unavailable"),
            ObjectStoreError::Backend(msg) => {
                error!(detail = %msg, "object store backend error");
                Self::internal("backend unavailable")
            }
        }
    }
}

impl From<uuid::Error> for AppError {
    fn from(_: uuid::Error) -> Self {
        Self::bad_request("invalid UUID format")
    }
}

impl From<dcfs_core::NodeNameError> for AppError {
    fn from(err: dcfs_core::NodeNameError) -> Self {
        Self::bad_request(format!("invalid name: {}", err))
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        Self::bad_request(format!("invalid JSON: {}", err))
    }
}
