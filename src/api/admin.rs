use crate::credits::{build_credit_groups, format_credit, resolve_group_expiry_level, CreditGroup};
use crate::error::{ApiError, ApiResult};
use crate::state::{local_date, now_ms, SharedState};
use crate::store::{Account, Settings};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

fn account_dto(a: &Account, now: i64) -> Value {
    json!({
        "id": a.id,
        "name": a.name,
        "uid": a.uid,
        "status": a.public_status(now),
        "enabled": a.enabled,
        "invalid": a.invalid,
        "masked_token": a.masked_token(),
        "has_refresh_token": a.refresh_token.is_some(),
        "expires_at": a.expires_at,
        "refresh_expires_at": a.refresh_expires_at,
        "endpoint": a.endpoint,
        "weight": a.weight,
        "created_at": a.created_at,
        "last_used_at": a.last_used_at,
        "last_refresh_at": a.last_refresh_at,
        "last_error": a.last_error,
        "stats": a.stats,
        // #1 daily check-in snapshot
        "checkin_last_at": a.checkin_last_at,
        "checkin_last_date": a.checkin_last_date,
        "checkin_checked_in": a.checkin_checked_in,
        "checkin_last_credit": a.checkin_last_credit,
        "checkin_last_streak": a.checkin_last_streak,
        "checkin_last_error": a.checkin_last_error,
        "checkin_skip_reason": a.checkin_skip_reason,
        // #2 read-only credit balance snapshot
        "enterprise_id": a.enterprise_id,
        "domain": a.domain,
        "is_oversea": a.is_oversea,
        "credits_left": a.credits_left,
        "credits_total": a.credits_total,
        "credits_used": a.credits_used,
        "credits_edition": a.credits_edition,
        "credits_expire_at": a.credits_expire_at,
        "credits_refresh_at": a.credits_refresh_at,
        "credits_unlimited": a.credits_unlimited,
        "credits_checked_at": a.credits_checked_at,
        "credits_error": a.credits_error,
        "credits_stale": a.credits_error.is_some(),
        "credits_groups": credit_groups_dto(a, now),
    })
}

fn credit_groups_dto(a: &Account, now: i64) -> Vec<Value> {
    let Some(resources) = a.credits_resources.as_ref() else {
        return Vec::new();
    };
    build_credit_groups(resources, a.is_oversea, now)
        .into_iter()
        .map(|g| group_dto(&g, now))
        .collect()
}

fn group_dto(g: &CreditGroup, now: i64) -> Value {
    json!({
        "kind": g.kind,
        "total": format_credit(g.total),
        "used": format_credit(g.used),
        "left": format_credit(g.left),
        "nearest_expire_at": g.nearest_expire_at,
        "nearest_usable_expire_at": g.nearest_usable_expire_at,
        "refresh_at": g.refresh_at,
        "is_trial_plan_base": g.is_trial_plan_base,
        "expiry_level": resolve_group_expiry_level(g, now),
    })
}

fn num_or_zero(s: Option<&str>) -> f64 {
    s.and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0)
}

pub async fn overview(State(state): State<SharedState>) -> Response {
    Json(state.overview().await).into_response()
}

pub async fn list_accounts(State(state): State<SharedState>) -> Response {
    let now = now_ms();
    let accounts: Vec<Value> = state
        .accounts()
        .await
        .iter()
        .map(|a| account_dto(a, now))
        .collect();
    Json(json!({"accounts": accounts})).into_response()
}

#[derive(Deserialize)]
pub struct AddAccount {
    #[serde(default)]
    pub name: Option<String>,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub uid: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub weight: Option<u32>,
    #[serde(default)]
    pub enterprise_id: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub is_oversea: Option<bool>,
}

pub async fn add_account(
    State(state): State<SharedState>,
    Json(req): Json<AddAccount>,
) -> Response {
    let token = req
        .access_token
        .trim()
        .trim_start_matches("Bearer ")
        .to_string();
    if token.is_empty() {
        return ApiError::bad_request("access_token is required").into_response();
    }
    let name = req
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "WorkBuddy".into());
    let acc = state
        .add_account(
            name,
            token,
            req.refresh_token,
            req.uid,
            req.endpoint,
            req.weight,
            req.enterprise_id,
            req.domain,
            req.is_oversea,
        )
        .await;
    Json(json!({"account": account_dto(&acc, now_ms())})).into_response()
}

#[derive(Deserialize)]
pub struct PatchAccount {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub weight: Option<u32>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub enterprise_id: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub is_oversea: Option<bool>,
}

pub async fn patch_account(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    Json(req): Json<PatchAccount>,
) -> Response {
    let endpoint = req.endpoint.map(Some);
    match state
        .update_account(
            &id,
            req.name,
            req.enabled,
            req.weight,
            endpoint,
            req.access_token,
            req.refresh_token,
            req.enterprise_id,
            req.domain,
            req.is_oversea,
        )
        .await
    {
        Some(acc) => Json(json!({"account": account_dto(&acc, now_ms())})).into_response(),
        None => {
            ApiError::new(StatusCode::NOT_FOUND, "not_found", "account not found").into_response()
        }
    }
}

pub async fn delete_account(State(state): State<SharedState>, Path(id): Path<String>) -> Response {
    if state.delete_account(&id).await {
        Json(json!({"ok": true})).into_response()
    } else {
        ApiError::new(StatusCode::NOT_FOUND, "not_found", "account not found").into_response()
    }
}

pub async fn refresh_account(State(state): State<SharedState>, Path(id): Path<String>) -> Response {
    match state.refresh_account(&id, true).await {
        Ok(acc) => Json(json!({"account": account_dto(&acc, now_ms())})).into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn test_account(State(state): State<SharedState>, Path(id): Path<String>) -> Response {
    match state.test_account(&id).await {
        Ok((latency, preview)) => Json(json!({
            "ok": true,
            "latency_ms": latency,
            "preview": preview,
        }))
        .into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn import_local(State(state): State<SharedState>) -> Response {
    match state.import_local_auth().await {
        Ok(acc) => Json(json!({"account": account_dto(&acc, now_ms())})).into_response(),
        Err(e) => e.into_response(),
    }
}

// -------------------------------------------------------- web sign-in (QR/SMS)

fn login_upstream_error(e: anyhow::Error) -> Response {
    ApiError::upstream(
        StatusCode::BAD_GATEWAY,
        format!("login failed: {e:#}"),
        None,
    )
    .into_response()
}

fn normalize_phone(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '+')
        .collect();
    if cleaned.starts_with('+') || cleaned.is_empty() {
        cleaned
    } else {
        format!("+86{cleaned}")
    }
}

async fn finalize_login(state: &SharedState, session_state: &str, ticket: &str) -> Response {
    match state.http.signin_finalize(session_state, ticket).await {
        Ok(token) => match state
            .login_account(
                token.access_token,
                token.refresh_token,
                token.expires_in,
                token.refresh_expires_in,
                token.enterprise_id,
            )
            .await
        {
            Ok(acc) => Json(json!({
                "status": "done",
                "account": account_dto(&acc, now_ms()),
            }))
            .into_response(),
            Err(e) => e.into_response(),
        },
        Err(e) => login_upstream_error(e),
    }
}

async fn finish_signin(state: &SharedState, session_state: &str, verify: &Value) -> Response {
    let status = verify.get("status").and_then(Value::as_str).unwrap_or("");
    match status {
        "ready_to_login" => {
            let Some(ticket) = verify
                .get("ticket")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return ApiError::upstream(
                    StatusCode::BAD_GATEWAY,
                    "login verification did not return a ticket",
                    None,
                )
                .into_response();
            };
            finalize_login(state, session_state, ticket).await
        }
        "confirm_bind" => {
            let Some(confirm_token) = verify
                .get("confirm_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return ApiError::bad_request("该手机号需要绑定确认，但上游未返回确认信息")
                    .into_response();
            };
            match state
                .http
                .signin_phone_confirm(session_state, confirm_token)
                .await
            {
                Ok(confirmed) => {
                    let confirmed_status = confirmed
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let ticket = confirmed
                        .get("ticket")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    match (confirmed_status, ticket) {
                        ("ready_to_login", Some(ticket)) => {
                            finalize_login(state, session_state, ticket).await
                        }
                        ("oneid_required", _) => ApiError::bad_request(
                            "该账号需要使用企业微信 / OneID 登录，请使用二维码或浏览器登录方式",
                        )
                        .into_response(),
                        (other, _) => ApiError::upstream(
                            StatusCode::BAD_GATEWAY,
                            format!("login confirmation returned unexpected status: {other}"),
                            None,
                        )
                        .into_response(),
                    }
                }
                Err(e) => login_upstream_error(e),
            }
        }
        "oneid_required" => ApiError::bad_request(
            "该账号需要使用企业微信 / OneID 登录，请使用二维码或浏览器登录方式",
        )
        .into_response(),
        "account_unavailable" => {
            let reason = verify
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("账号当前不可用");
            ApiError::bad_request(reason.to_string()).into_response()
        }
        "register_required" => {
            ApiError::bad_request("该手机号尚未注册 WorkBuddy，无法直接登录").into_response()
        }
        other => ApiError::upstream(
            StatusCode::BAD_GATEWAY,
            format!("login returned unexpected status: {other}"),
            None,
        )
        .into_response(),
    }
}

/// Start an external-login request. Returns the URL the user should open (the
/// official login page supports WeChat QR and phone SMS). The page hands the
/// resulting token back keyed by `state`, which the console then polls.
pub async fn login_handoff_start(State(state): State<SharedState>) -> Response {
    match state.http.plugin_auth_state().await {
        Ok((state_id, auth_url)) => Json(json!({
            "state": state_id,
            "auth_url": auth_url,
        }))
        .into_response(),
        Err(e) => login_upstream_error(e),
    }
}

#[derive(Deserialize)]
pub struct LoginPollQuery {
    pub state: String,
}

pub async fn login_handoff_poll(
    State(state): State<SharedState>,
    Query(q): Query<LoginPollQuery>,
) -> Response {
    match state.http.plugin_auth_token(&q.state).await {
        Ok(None) => Json(json!({"status": "pending"})).into_response(),
        Ok(Some(token)) => match state
            .login_account(
                token.access_token,
                token.refresh_token,
                token.expires_in,
                token.refresh_expires_in,
                token.enterprise_id,
            )
            .await
        {
            Ok(acc) => Json(json!({
                "status": "done",
                "account": account_dto(&acc, now_ms()),
            }))
            .into_response(),
            Err(e) => e.into_response(),
        },
        Err(e) => login_upstream_error(e),
    }
}

pub async fn login_sms_start(State(state): State<SharedState>) -> Response {
    match state.http.signin_phone_start().await {
        Ok(session_state) => Json(json!({"session_state": session_state})).into_response(),
        Err(e) => login_upstream_error(e),
    }
}

#[derive(Deserialize)]
pub struct SmsSendRequest {
    pub session_state: String,
    pub phone: String,
}

pub async fn login_sms_send(
    State(state): State<SharedState>,
    Json(req): Json<SmsSendRequest>,
) -> Response {
    let phone = normalize_phone(&req.phone);
    if phone.is_empty() {
        return ApiError::bad_request("手机号格式不正确").into_response();
    }
    match state
        .http
        .signin_phone_send_sms(&req.session_state, &phone)
        .await
    {
        Ok(result) => Json(json!({
            "status": result.status,
            "retry_after": result.retry_after,
            "captcha_app_id": result.captcha_app_id,
        }))
        .into_response(),
        Err(e) => login_upstream_error(e),
    }
}

#[derive(Deserialize)]
pub struct SmsVerifyRequest {
    pub session_state: String,
    pub phone: String,
    pub code: String,
}

pub async fn login_sms_verify(
    State(state): State<SharedState>,
    Json(req): Json<SmsVerifyRequest>,
) -> Response {
    let phone = normalize_phone(&req.phone);
    if phone.is_empty() {
        return ApiError::bad_request("手机号格式不正确").into_response();
    }
    let verify = match state
        .http
        .signin_phone_verify(&req.session_state, &phone, req.code.trim())
        .await
    {
        Ok(v) => v,
        Err(e) => return login_upstream_error(e),
    };
    finish_signin(&state, &req.session_state, &verify).await
}

#[derive(Deserialize)]
pub struct ModelsQuery {
    #[serde(default)]
    pub refresh: Option<String>,
}

fn query_flag(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

pub async fn list_models(
    State(state): State<SharedState>,
    Query(q): Query<ModelsQuery>,
) -> Response {
    if query_flag(q.refresh.as_deref()) {
        if let Err(e) = state.refresh_models().await {
            tracing::warn!("model refresh failed: {}", e.message);
        }
    }
    let (models, err) = state.models().await;
    let data: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "id": m.get("id").cloned().unwrap_or(Value::Null),
                "name": m.get("name").cloned().unwrap_or(Value::Null),
                "context_window": m.get("maxInputTokens").cloned().unwrap_or(Value::Null),
                "max_output_tokens": m.get("maxOutputTokens").cloned().unwrap_or(Value::Null),
                "supports_tools": m.get("supportsToolCall").cloned().unwrap_or(Value::Bool(true)),
                "supports_reasoning": m.get("supportsReasoning").cloned().unwrap_or(Value::Bool(true)),
                "supports_images": m.get("supportsImages").cloned().unwrap_or(Value::Bool(true)),
                "tags": m.get("tags").cloned().unwrap_or(Value::Array(vec![])),
                "reasoning": m.get("reasoning").cloned().unwrap_or(Value::Null),
                "only_reasoning": m.get("onlyReasoning").cloned().unwrap_or(Value::Bool(false)),
                "context_window": m
                    .get("contextWindow")
                    .cloned()
                    .unwrap_or(Value::Null),
                "url": m.get("url").cloned().unwrap_or(Value::Null),
                "api": m.get("api").cloned().unwrap_or(Value::Null),
                "description_zh": m.get("descriptionZh").cloned().unwrap_or(Value::Null),
                "description_en": m.get("descriptionEn").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Json(json!({"models": data, "error": err})).into_response()
}

pub async fn list_keys(State(state): State<SharedState>) -> Response {
    let store = state.store.read().await;
    Json(json!({"keys": store.api_keys})).into_response()
}

#[derive(Deserialize)]
pub struct NewKey {
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn create_key(State(state): State<SharedState>, Json(req): Json<NewKey>) -> Response {
    let name = req.name.unwrap_or_else(|| "api-key".into());
    let key = state.create_key(name).await;
    Json(json!({"key": key})).into_response()
}

pub async fn delete_key(State(state): State<SharedState>, Path(id): Path<String>) -> Response {
    if state.delete_key(&id).await {
        Json(json!({"ok": true})).into_response()
    } else {
        ApiError::new(StatusCode::NOT_FOUND, "not_found", "key not found").into_response()
    }
}

pub async fn get_settings(State(state): State<SharedState>) -> Response {
    Json(json!({"settings": state.settings().await})).into_response()
}

pub async fn put_settings(
    State(state): State<SharedState>,
    Json(mut s): Json<Settings>,
) -> ApiResult<Response> {
    if !matches!(
        s.rotation_strategy.as_str(),
        "round_robin" | "least_recent" | "weighted"
    ) {
        return Err(ApiError::bad_request(
            "rotation_strategy must be round_robin, least_recent or weighted",
        ));
    }
    s.max_retries = s.max_retries.clamp(1, 20);
    s.cooldown_secs = s.cooldown_secs.clamp(1, 3600);
    s.failure_cooldown_secs = s.failure_cooldown_secs.clamp(1, 3600);
    s.refresh_before_secs = s.refresh_before_secs.clamp(0, 86_400);
    s.checkin_interval_secs = s.checkin_interval_secs.clamp(60, 86_400);
    s.checkin_endpoint = s
        .checkin_endpoint
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    s.credits_refresh_interval_secs = s.credits_refresh_interval_secs.min(86_400);
    state.update_settings(s.clone()).await;
    Ok(Json(json!({"settings": s})).into_response())
}

// --------------------------------------------------------------- #1 check-in

pub async fn get_checkin(State(state): State<SharedState>) -> Response {
    let settings = state.settings().await;
    let now = now_ms();
    let today = local_date(now);
    let accounts = state.accounts().await;
    let mut list = Vec::new();
    let mut credits_today = 0i64;
    let mut claimed_today = 0i64;
    let mut eligible_total = 0i64;
    for a in accounts {
        let eligible = a.enabled && !a.invalid;
        if eligible {
            eligible_total += 1;
        }
        let checked_today = a.checkin_last_date.as_deref() == Some(today.as_str())
            && a.checkin_checked_in == Some(true);
        if checked_today {
            claimed_today += 1;
            credits_today += a.checkin_last_credit.unwrap_or(0);
        }
        list.push(json!({
            "id": a.id,
            "name": a.name,
            "status": a.public_status(now),
            "eligible": eligible,
            "today_checked_in": checked_today,
            "checked_in": a.checkin_checked_in,
            "credit": a.checkin_last_credit,
            "streak_days": a.checkin_last_streak,
            "last_at": a.checkin_last_at,
            "last_date": a.checkin_last_date,
            "error": a.checkin_last_error,
            "skip_reason": a.checkin_skip_reason,
        }));
    }
    Json(json!({
        "enabled": settings.checkin_enabled,
        "interval_secs": settings.checkin_interval_secs,
        "today": today,
        "accounts": list,
        "credits_today": credits_today,
        "claimed_today": claimed_today,
        "eligible_total": eligible_total,
        "total": eligible_total,
    }))
    .into_response()
}

pub async fn account_checkin(State(state): State<SharedState>, Path(id): Path<String>) -> Response {
    match state.checkin_account(&id, true).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------- #2 credits

pub async fn get_credits(State(state): State<SharedState>) -> Response {
    let now = now_ms();
    let accounts = state.accounts().await;
    let mut list = Vec::new();
    let mut expiring: Vec<Value> = Vec::new();
    let mut unlimited_count = 0i64;
    let mut total_left = 0.0f64;
    for a in &accounts {
        let groups = credit_groups_dto(a, now);
        if a.credits_unlimited {
            unlimited_count += 1;
        } else {
            total_left += num_or_zero(a.credits_left.as_deref());
        }
        for g in &groups {
            if g.get("expiry_level").and_then(Value::as_str).is_some() {
                expiring.push(json!({
                    "account_id": a.id,
                    "account_name": a.name,
                    "kind": g.get("kind"),
                    "left": g.get("left"),
                    "expire_at": g.get("nearest_usable_expire_at").or_else(|| g.get("refresh_at")),
                    "level": g.get("expiry_level"),
                }));
            }
        }
        list.push(json!({
            "id": a.id,
            "name": a.name,
            "status": a.public_status(now),
            "left": a.credits_left,
            "total": a.credits_total,
            "used": a.credits_used,
            "edition": a.credits_edition,
            "unlimited": a.credits_unlimited,
            "refresh_at": a.credits_refresh_at,
            "expire_at": a.credits_expire_at,
            "checked_at": a.credits_checked_at,
            "error": a.credits_error,
            "stale": a.credits_error.is_some(),
            "groups": groups,
        }));
    }
    Json(json!({
        "accounts": list,
        "expiring_72h": expiring,
        "unlimited_count": unlimited_count,
        "total_left": format_credit(total_left),
    }))
    .into_response()
}

pub async fn account_credits_refresh(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Response {
    match state.refresh_credits(&id, true).await {
        Ok(acc) => Json(json!({
            "status": "ok",
            "account": account_dto(&acc, now_ms()),
        }))
        .into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn logs(State(state): State<SharedState>) -> Response {
    let store = state.store.read().await;
    Json(json!({"recent": store.recent, "totals": store.totals})).into_response()
}

pub async fn info(State(state): State<SharedState>) -> Response {
    Json(json!({
        "name": "workbuddy-proxy",
        "version": env!("CARGO_PKG_VERSION"),
        "bind": state.config.server.bind,
        "upstream": state.config.upstream.endpoint,
        "started_at": state.started_at,
        "now": now_ms(),
        "admin_token_required": true,
        "endpoints": {
            "openai": ["/v1/models", "/v1/chat/completions"],
            "responses": ["/v1/responses"],
            "anthropic": ["/v1/messages", "/v1/messages/count_tokens"],
            "workbuddy": [
                "/v1/workbuddy/queue/status",
                "/v1/workbuddy/queue/cancel",
                "/v1/workbuddy/chat/busy",
                "/v1/workbuddy/chat/prediction",
                "/v1/workbuddy/chat/decisions",
                "/v1/workbuddy/feature-flags/check",
                "/v1/workbuddy/product-config/refresh",
            ],
        }
    }))
    .into_response()
}
