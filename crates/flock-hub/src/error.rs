use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use flock_core::FlockError;
use serde_json::json;

pub struct HubHttpError(pub FlockError);

impl From<FlockError> for HubHttpError {
    fn from(err: FlockError) -> Self {
        Self(err)
    }
}

impl IntoResponse for HubHttpError {
    fn into_response(self) -> Response {
        if let FlockError::Internal(message) = &self.0 {
            for (code, status) in [
                ("SESSIONGRAPH_BUSY", StatusCode::SERVICE_UNAVAILABLE),
                ("SESSIONGRAPH_UNSUPPORTED_NEWER", StatusCode::CONFLICT),
            ] {
                if message
                    .split_once(':')
                    .is_some_and(|(prefix, _)| prefix == code)
                {
                    return (status, Json(json!({"code": code, "error": message}))).into_response();
                }
            }
        }
        let status = match &self.0 {
            FlockError::PermissionDenied(_)
            | FlockError::EchoGuard(_)
            | FlockError::GloballyPaused => StatusCode::FORBIDDEN,
            FlockError::NotFound(_) => StatusCode::NOT_FOUND,
            FlockError::InvalidRequest(_) | FlockError::Serde(_) => StatusCode::BAD_REQUEST,
            FlockError::HopLimitExceeded { .. } => StatusCode::TOO_MANY_REQUESTS,
            FlockError::Storage(_) | FlockError::Io(_) | FlockError::Internal(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let body = Json(json!({
            "error": self.0.to_string(),
        }));
        (status, body).into_response()
    }
}
