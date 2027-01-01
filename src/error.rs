use axum::body::Body;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    pub kind: String,
    pub code: Option<String>,
    pub request_id: Option<String>,
    /// Rate-limit / capacity-queue details, boxed so the common error variant
    /// stays small.
    pub extra: Option<Box<ErrorExtra>>,
}

/// Optional transport hints attached to an [`ApiError`].
#[derive(Debug, Clone, Default)]
pub struct ErrorExtra {
    /// Seconds the caller should wait before retrying.
    pub retry_after: Option<u64>,
    /// WorkBuddy capacity-queue details (position, size, estimated wait, ...)
    /// when the request was rejected with 6020/6021/6022.
    pub data: Option<serde_json::Value>,
}

impl ApiError {
    pub fn retry_after(&self) -> Option<u64> {
        self.extra.as_ref().and_then(|e| e.retry_after)
    }
}

impl ApiError {
    pub fn new(status: StatusCode, kind: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            kind: kind.into(),
            code: None,
            request_id: None,
            extra: None,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request_error", message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "authentication_error", message)
    }

    pub fn upstream(status: StatusCode, message: impl Into<String>, code: Option<String>) -> Self {
        Self {
            status,
            message: message.into(),
            kind: "upstream_error".into(),
            code,
            request_id: None,
            extra: None,
        }
    }

    /// A capacity-queue rejection. It is retryable on the same account: the
    /// client should wait for the queue slot instead of the proxy cooling the
    /// account down and rotating to another one (which would scatter the
    /// queued request).
    pub fn queue(
        code: i64,
        message: impl Into<String>,
        retry_after: Option<u64>,
        data: Option<serde_json::Value>,
    ) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: message.into(),
            kind: "rate_limit_error".into(),
            code: Some(code.to_string()),
            request_id: None,
            extra: Some(Box::new(ErrorExtra { retry_after, data })),
        }
    }

    pub fn openai_body(&self) -> serde_json::Value {
        let mut error = json!({
            "message": self.message,
            "type": self.kind,
            "code": self.code,
            "request_id": self.request_id,
        });
        if let Some(extra) = &self.extra {
            if let Some(retry_after) = extra.retry_after {
                error["retry_after"] = json!(retry_after);
            }
            if let Some(data) = &extra.data {
                error["data"] = data.clone();
            }
        }
        json!({ "error": error })
    }

    pub fn anthropic_body(&self) -> serde_json::Value {
        json!({
            "type": "error",
            "error": {
                "type": match self.kind.as_str() {
                    "invalid_request_error" => "invalid_request_error",
                    "authentication_error" => "authentication_error",
                    "rate_limit_error" => "rate_limit_error",
                    _ => "api_error",
                },
                "message": self.message,
                "code": self.code,
                "retry_after": self.retry_after(),
            }
        })
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.status, axum::Json(self.openai_body())).into_response();
        if let Some(retry_after) = self.retry_after() {
            if let Ok(value) = axum::http::HeaderValue::from_str(&retry_after.to_string()) {
                response.headers_mut().insert("retry-after", value);
            }
        }
        response
    }
}

/// Convert an error into a unified Anthropic-style HTTP response.
pub fn anthropic_error(e: ApiError) -> Response {
    let mut response = Response::new(Body::from(e.anthropic_body().to_string()));
    *response.status_mut() = e.status;
    if let Some(retry_after) = e.retry_after() {
        if let Ok(value) = axum::http::HeaderValue::from_str(&retry_after.to_string()) {
            response.headers_mut().insert("retry-after", value);
        }
    }
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    response
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.status, self.message)
    }
}

impl std::error::Error for ApiError {}

pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_error_carries_retry_hint_and_details() {
        let err = ApiError::queue(
            6020,
            "queued",
            Some(5),
            Some(json!({"queue_position": 3, "queue_size": 20})),
        );
        assert_eq!(err.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(err.code.as_deref(), Some("6020"));
        assert_eq!(err.retry_after(), Some(5));
        let body = err.openai_body();
        assert_eq!(body["error"]["type"], "rate_limit_error");
        assert_eq!(body["error"]["retry_after"], 5);
        assert_eq!(body["error"]["data"]["queue_position"], 3);
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            Some("5")
        );
    }
}
