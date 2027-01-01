//! WorkBuddy 5.11.8 satellite endpoints.
//!
//! These mirror the non-inference `/v2` and `/v3` APIs the desktop client and
//! CLI call around a chat turn: capacity-queue status/cancel, model busy
//! levels, credit prediction, structured decisions, feature flags and the
//! remote product configuration. They all use the same account pool and
//! identity headers as a chat request, but a failure here never cools an
//! account down: they are advisory calls, not inference.
//!
//! The local paths are grouped under `/v1/workbuddy/*` (using the same API-key
//! auth as `/v1`) so an OpenAI/Anthropic client cannot accidentally invoke
//! them, and an admin console can use them through `/admin/api/*`.

use crate::conversation::ConversationIds;
use crate::error::{ApiError, ApiResult};
use crate::state::SharedState;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct ModelBody {
    pub model: String,
}

#[derive(Deserialize)]
pub struct ModelsBody {
    pub models: Vec<String>,
}

/// `POST /v1/workbuddy/queue/status`
pub async fn queue_status(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(req): Json<ModelBody>,
) -> Response {
    if req.model.trim().is_empty() {
        return ApiError::bad_request("model is required").into_response();
    }
    let conversation = ConversationIds::from_request(&headers, &Value::Null);
    match state.queue_status(req.model.trim(), &conversation).await {
        Ok(data) => Json(json!({"code": 0, "data": data})).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /v1/workbuddy/queue/cancel`
pub async fn queue_cancel(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(req): Json<ModelBody>,
) -> Response {
    if req.model.trim().is_empty() {
        return ApiError::bad_request("model is required").into_response();
    }
    let conversation = ConversationIds::from_request(&headers, &Value::Null);
    match state.queue_cancel(req.model.trim(), &conversation).await {
        Ok(v) => Json(json!({"code": 0, "data": v})).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /v1/workbuddy/chat/busy`
pub async fn chat_busy(State(state): State<SharedState>, Json(req): Json<ModelsBody>) -> Response {
    if req.models.is_empty() {
        return ApiError::bad_request("models must not be empty").into_response();
    }
    match state.model_busy(&req.models).await {
        Ok(data) => Json(json!({"code": 0, "data": data})).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /v1/workbuddy/chat/prediction`
///
/// The body is forwarded as-is to `/v2/chat/prediction`; the caller (typically
/// the console UI) builds the `prediction_type`/`context` payload.
pub async fn chat_prediction(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let conversation = ConversationIds::from_request(&headers, &body);
    match state.credit_prediction(&body, &conversation).await {
        Ok(data) => Json(json!({"code": 0, "data": data})).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /v1/workbuddy/chat/decisions`
pub async fn chat_decisions(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if body.get("model").and_then(Value::as_str).is_none() {
        return ApiError::bad_request("model is required").into_response();
    }
    if let Err(e) = validate_decisions_body(&body) {
        return e.into_response();
    }
    let conversation = ConversationIds::from_request(&headers, &body);
    match state.chat_decisions(&body, &conversation).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
pub struct FeatureFlagQuery {
    pub ename: String,
    #[serde(default)]
    pub custom_value: Option<String>,
}

/// `GET /v1/workbuddy/feature-flags/check?ename=...`
pub async fn feature_flags_check(
    State(state): State<SharedState>,
    Query(q): Query<FeatureFlagQuery>,
) -> Response {
    if q.ename.trim().is_empty() {
        return ApiError::bad_request("ename is required").into_response();
    }
    match state
        .feature_flag(q.ename.trim(), q.custom_value.as_deref())
        .await
    {
        Ok(hit) => Json(json!({"code": 0, "data": {"hit": hit}})).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /v1/workbuddy/product-config/refresh`
pub async fn product_config_refresh(State(state): State<SharedState>) -> Response {
    match state.refresh_models().await {
        Ok(models) => {
            let cache = state.models.read().await;
            Json(json!({
                "code": 0,
                "models": models.len(),
                "config": cache.remote_config,
            }))
            .into_response()
        }
        Err(e) => e.into_response(),
    }
}

// ----------------------------------------------------------------- admin API

/// `GET /admin/api/product-config`
pub async fn admin_product_config(State(state): State<SharedState>) -> Response {
    match state.product_config().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /admin/api/accounts/{id}/logout` — revoke the upstream refresh token.
pub async fn admin_logout(
    State(state): State<SharedState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let Some(acc) = state.account(&id).await else {
        return ApiError::new(StatusCode::NOT_FOUND, "not_found", "account not found")
            .into_response();
    };
    let Some(refresh_token) = acc.refresh_token.clone() else {
        return ApiError::bad_request("account has no refresh token to revoke").into_response();
    };
    match state.http.plugin_logout(&refresh_token).await {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => ApiError::upstream(
            StatusCode::BAD_GATEWAY,
            format!("logout failed: {e:#}"),
            None,
        )
        .into_response(),
    }
}

/// `POST /admin/api/accounts/{id}/refresh` already exists in `admin.rs`; this
/// handler adds the missing device-code login start for browser handoff.
#[derive(Deserialize)]
pub struct DeviceCodeQuery {
    /// The page path to send the browser back to, e.g. `/account`.
    #[serde(default = "default_device_target")]
    pub target: String,
}

fn default_device_target() -> String {
    "/".into()
}

/// `POST /admin/api/login/device?target=/`
pub async fn admin_device_login(
    State(state): State<SharedState>,
    Query(q): Query<DeviceCodeQuery>,
) -> Response {
    match state.http.device_auth_code(&q.target).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => ApiError::upstream(
            StatusCode::BAD_GATEWAY,
            format!("device login failed: {e:#}"),
            None,
        )
        .into_response(),
    }
}

/// Exposed for unit tests: validate the decisions body constraints the official
/// client enforces before calling `/v2/chat/decisions` (input <= 32KB, total
/// payload <= 256KB, at most 128 questions).
pub fn validate_decisions_body(body: &Value) -> ApiResult<()> {
    let input = body
        .get("input")
        .ok_or_else(|| ApiError::bad_request("input is required"))?;
    let input_len = match input {
        Value::String(s) => s.len(),
        Value::Array(_) => input.to_string().len(),
        _ => {
            return Err(ApiError::bad_request(
                "input must be a string or an array of messages",
            ))
        }
    };
    if input_len > 32 * 1024 {
        return Err(ApiError::bad_request("input exceeds 32KB"));
    }
    if body.to_string().len() > 256 * 1024 {
        return Err(ApiError::bad_request("payload exceeds 256KB"));
    }
    if let Some(questions) = body.get("questions").and_then(Value::as_array) {
        if questions.len() > 128 {
            return Err(ApiError::bad_request("too many questions (max 128)"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_body_rejects_oversized_input() {
        let body =
            json!({"model": "jev-decision", "input": "x".repeat(33 * 1024), "questions": []});
        assert!(validate_decisions_body(&body)
            .unwrap_err()
            .message
            .contains("32KB"));
    }

    #[test]
    fn decisions_body_accepts_reasonable_payload() {
        let body = json!({"model": "jev-decision", "input": "hello", "questions": []});
        assert!(validate_decisions_body(&body).is_ok());
    }

    #[test]
    fn decisions_body_limits_question_count() {
        let questions: Vec<Value> = (0..129)
            .map(|i| json!({"name": format!("q{i}"), "type": "predicate", "instructions": "x"}))
            .collect();
        let body = json!({"model": "jev-decision", "input": "hello", "questions": questions});
        assert!(validate_decisions_body(&body)
            .unwrap_err()
            .message
            .contains("128"));
    }
}
