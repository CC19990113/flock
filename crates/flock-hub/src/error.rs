use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use flock_core::FlockError;
use flock_sessiongraph::SessionGraphError;
use rmcp::{ErrorData, model::ErrorCode};
use serde_json::json;

/// Preserve the engine error until the HTTP or MCP boundary.
pub struct SessionGraphFailure(pub SessionGraphError);

// SessionGraph jobs also send prefixed diagnostics through FlockError::Internal.
fn graph_status(code: &str) -> Option<(StatusCode, ErrorCode, bool)> {
    Some(match code {
        "SESSIONGRAPH_INVALID_REQUEST" => {
            (StatusCode::BAD_REQUEST, ErrorCode::INVALID_PARAMS, false)
        }
        "SESSIONGRAPH_NOT_FOUND" => (StatusCode::NOT_FOUND, ErrorCode(-32004), false),
        "SESSIONGRAPH_BUSY" | "SESSIONGRAPH_UNAVAILABLE" => {
            (StatusCode::SERVICE_UNAVAILABLE, ErrorCode(-32009), true)
        }
        "SESSIONGRAPH_UNSUPPORTED_NEWER" => (StatusCode::CONFLICT, ErrorCode(-32010), false),
        "SESSIONGRAPH_PERMISSION_DENIED" => (StatusCode::FORBIDDEN, ErrorCode(-32003), false),
        "SESSIONGRAPH_TIMEOUT" => (StatusCode::REQUEST_TIMEOUT, ErrorCode(-32008), true),
        "SESSIONGRAPH_CORRUPT" | "SESSIONGRAPH_IO" => (
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::INTERNAL_ERROR,
            false,
        ),
        _ => return None,
    })
}

impl SessionGraphFailure {
    fn code(&self) -> &'static str {
        // Only refine generic I/O. Explicit storage diagnostics take priority.
        let code = self.0.code();
        if code != "SESSIONGRAPH_IO" {
            return code;
        }
        let SessionGraphError::Io(msg) = &self.0 else {
            return code;
        };
        // graph_detail_error sends a structured diagnostic. A hub's display
        // name must never decide the failure category or whether to retry.
        if msg.trim_start().starts_with(['{', '[']) {
            // Malformed or incomplete objects must not fall through to the
            // plain-text classifier, which would also scan untrusted fields.
            let Ok(value) = serde_json::from_str::<serde_json::Value>(msg) else {
                return code;
            };
            let Some(remote) = value["code"].as_str() else {
                return code;
            };
            return match remote.trim().to_ascii_lowercase().as_str() {
                "fed_permission_denied" | "permission_denied" => "SESSIONGRAPH_PERMISSION_DENIED",
                "timeout" => "SESSIONGRAPH_TIMEOUT",
                "unavailable" => "SESSIONGRAPH_UNAVAILABLE",
                _ => code,
            };
        }
        let lower = msg.to_ascii_lowercase();
        let words = |word| {
            lower
                .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                .any(|part| part == word)
        };
        if lower.contains("permission denied")
            || words("permission_denied")
            || words("forbidden")
            || lower.contains("access denied")
        {
            "SESSIONGRAPH_PERMISSION_DENIED"
        } else if words("timeout") || lower.contains("timed out") {
            "SESSIONGRAPH_TIMEOUT"
        } else if words("unavailable") || lower.contains("connection refused") {
            "SESSIONGRAPH_UNAVAILABLE"
        } else {
            code
        }
    }

    fn into_message(self) -> String {
        match self.0 {
            SessionGraphError::InvalidRequest(s)
            | SessionGraphError::NotFound(s)
            | SessionGraphError::Corrupt(s)
            | SessionGraphError::Io(s) => s,
        }
    }
}

impl IntoResponse for SessionGraphFailure {
    fn into_response(self) -> Response {
        let code = self.code();
        let (status, _, retryable) = graph_status(code).expect("known SessionGraph error");
        let message = self.into_message();
        let error = if message
            .split_once(':')
            .is_some_and(|(prefix, _)| prefix == code)
        {
            message
        } else {
            format!("{code}: {message}")
        };
        graph_response(status, code, &error, retryable)
    }
}

fn graph_response(status: StatusCode, code: &str, error: &str, retryable: bool) -> Response {
    (
        status,
        Json(json!({"code": code, "error": error, "retryable": retryable})),
    )
        .into_response()
}

impl From<SessionGraphFailure> for ErrorData {
    fn from(failure: SessionGraphFailure) -> Self {
        let code = failure.code();
        let (status, rpc, retryable) = graph_status(code).expect("known SessionGraph error");
        Self::new(
            rpc,
            failure.into_message(),
            Some(json!({
                "code": code,
                "category": code.trim_start_matches("SESSIONGRAPH_").to_ascii_lowercase(),
                "http_status": status.as_u16(),
                "retryable": retryable,
            })),
        )
    }
}

pub struct HubHttpError(pub FlockError);

impl From<FlockError> for HubHttpError {
    fn from(err: FlockError) -> Self {
        Self(err)
    }
}

impl IntoResponse for HubHttpError {
    fn into_response(self) -> Response {
        if let FlockError::ModuleRequired {
            module,
            message,
            install_hint,
        } = self.0
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(flock_core::ModuleRequiredPayload {
                    error: "module_required".to_string(),
                    module,
                    message,
                    install_hint,
                }),
            )
                .into_response();
        }
        if let FlockError::Internal(message) = &self.0
            && let Some((code, _)) = message.split_once(':')
            && let Some((status, _, retryable)) = graph_status(code)
        {
            return graph_response(status, code, message, retryable);
        }
        let status = match &self.0 {
            FlockError::PermissionDenied(_)
            | FlockError::EchoGuard(_)
            | FlockError::GloballyPaused => StatusCode::FORBIDDEN,
            FlockError::NotFound(_) => StatusCode::NOT_FOUND,
            FlockError::Conflict(_) => StatusCode::CONFLICT,
            FlockError::InvalidRequest(_) | FlockError::Serde(_) => StatusCode::BAD_REQUEST,
            FlockError::HopLimitExceeded { .. } => StatusCode::TOO_MANY_REQUESTS,
            FlockError::ModuleRequired { .. } => StatusCode::SERVICE_UNAVAILABLE,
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
