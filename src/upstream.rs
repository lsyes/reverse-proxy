use crate::config::UpstreamConfig;
use crate::conversation::ConversationIds;
use anyhow::{Context, Result};
use reqwest::{Response, StatusCode};
use serde_json::Value;
use std::time::Duration;

#[derive(Clone)]
pub struct UpstreamClient {
    http: reqwest::Client,
    pub cfg: UpstreamConfig,
}

#[derive(Debug, Clone)]
pub struct RefreshResult {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
    pub refresh_expires_in: Option<i64>,
}

impl UpstreamClient {
    pub fn new(cfg: UpstreamConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .connect_timeout(Duration::from_secs(cfg.connect_timeout_secs))
            .pool_idle_timeout(Duration::from_secs(90))
            // reqwest enables transparent decompression only when the matching
            // compression feature is selected.
            .gzip(true)
            .brotli(true)
            .deflate(true)
            .build()
            .context("building http client")?;
        Ok(Self { http, cfg })
    }

    fn base(endpoint: &str) -> String {
        endpoint.trim_end_matches('/').to_string()
    }

    pub async fn chat(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        model: &str,
        body: &Value,
        conversation: &ConversationIds,
    ) -> Result<Response> {
        let url = format!("{}/v2/chat/completions", Self::base(endpoint));
        let mut req = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("X-Model-ID", model)
            .header("X-Request-ID", &conversation.message_id)
            .header("X-Product", &self.cfg.product_type)
            .header("X-Agent-Intent", "craft")
            .header("X-Agent-Type", "main")
            .header("X-CodeBuddy-Request", "1")
            .header("X-Product-Version", &self.cfg.product_version)
            .header("X-IDE-Type", &self.cfg.ide_type)
            .header("X-IDE-Name", &self.cfg.ide_name)
            .header("X-IDE-Version", &self.cfg.product_version)
            .header("User-Agent", &self.cfg.user_agent)
            .json(body);
        if !uid.is_empty() {
            req = req.header("X-User-Id", uid);
        }
        req = req
            .header("X-Conversation-ID", &conversation.conversation_id)
            .header("X-Conversation-Request-ID", &conversation.request_id)
            .header("X-Conversation-Message-ID", &conversation.message_id);
        req.send().await.context("sending upstream chat request")
    }

    pub async fn refresh(&self, endpoint: &str, refresh_token: &str) -> Result<RefreshResult> {
        let url = format!("{}/v2/plugin/auth/token/refresh", Self::base(endpoint));
        let resp = self
            .http
            .post(&url)
            .header("X-Refresh-Token", refresh_token)
            .header("X-Auth-Refresh-Source", "plugin")
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("User-Agent", &self.cfg.user_agent)
            .json(&serde_json::json!({}))
            .send()
            .await
            .context("sending token refresh request")?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!("refresh HTTP {}: {}", status.as_u16(), truncate(&text, 500));
        }
        let v: Value = serde_json::from_str(&text)
            .with_context(|| format!("refresh response is not json: {}", truncate(&text, 300)))?;
        let data = v.get("data").cloned().unwrap_or(Value::Null);
        let access = data
            .get("accessToken")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "refresh response missing accessToken: {}",
                    truncate(&text, 300)
                )
            })?;
        Ok(RefreshResult {
            access_token: access.to_string(),
            refresh_token: data
                .get("refreshToken")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            expires_in: data.get("expiresIn").and_then(Value::as_i64),
            refresh_expires_in: data.get("refreshExpiresIn").and_then(Value::as_i64),
        })
    }

    pub async fn fetch_models(&self, endpoint: &str, token: &str, uid: &str) -> Result<Value> {
        let url = format!("{}/v2/enterprises/personal/models", Self::base(endpoint));
        let mut req = self
            .http
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json")
            .header("X-Product-Version", &self.cfg.product_version)
            .header("X-Product", &self.cfg.product_type)
            .header("X-IDE-Type", &self.cfg.ide_type)
            .header("X-IDE-Name", &self.cfg.ide_name)
            .header("X-IDE-Version", &self.cfg.product_version)
            .header("User-Agent", &self.cfg.user_agent);
        if !uid.is_empty() {
            req = req.header("X-User-Id", uid);
        }
        let resp = req.send().await.context("fetching models")?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!("models HTTP {}: {}", status.as_u16(), truncate(&text, 400));
        }
        serde_json::from_str(&text)
            .with_context(|| format!("models response is not json: {}", truncate(&text, 300)))
    }
}

// ------------------------------------------------------------------ check-in

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CheckinStatus {
    pub active: bool,
    pub today_checked_in: bool,
    pub streak_days: i64,
    pub daily_credit: i64,
    pub today_credit: i64,
    pub is_streak_day: bool,
    pub next_streak_day: i64,
    pub end_time: Option<String>,
    pub activity_name: Option<String>,
}

#[derive(Debug, Clone)]
pub enum CheckinOutcome {
    Claimed {
        credit: i64,
        streak_days: i64,
        is_streak_day: bool,
    },
    AlreadyClaimed,
    NotEligible(String),
    Ended(String),
    Failed {
        code: i64,
        msg: String,
    },
}

/// Auth/transport/business failure shared by the billing and check-in calls.
///
/// The gateway answers a bad token with HTTP 401 and a plain `{error: ...}`
/// object, not the usual `{code, msg}` envelope, so status is classified
/// before the JSON body is parsed.
#[derive(Debug, Clone)]
pub enum CheckinError {
    Unauthorized,
    Http(u16, String),
    Business(i64, String),
    Decode(String),
}

impl std::fmt::Display for CheckinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckinError::Unauthorized => write!(f, "upstream returned HTTP 401"),
            CheckinError::Http(status, body) => {
                write!(
                    f,
                    "upstream returned HTTP {status}: {}",
                    truncate(body, 300)
                )
            }
            CheckinError::Business(code, msg) => write!(f, "upstream business error {code}: {msg}"),
            CheckinError::Decode(msg) => write!(f, "invalid upstream response: {msg}"),
        }
    }
}

impl std::error::Error for CheckinError {}

fn value_i64(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_u64().map(|n| n as i64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0)
}

fn value_bool(v: &Value) -> bool {
    v.as_bool()
        .or_else(|| v.as_str().map(|s| matches!(s, "true" | "1")))
        .unwrap_or(false)
}

/// Parse `checkin-activity-status`. Pure so it can be tested without network.
pub fn parse_checkin_status(status: u16, body: &str) -> Result<CheckinStatus, CheckinError> {
    if status == 401 {
        return Err(CheckinError::Unauthorized);
    }
    if !(200..300).contains(&status) {
        return Err(CheckinError::Http(status, truncate(body, 500)));
    }
    let v: Value = serde_json::from_str(body)
        .map_err(|_| CheckinError::Decode(format!("not json: {}", truncate(body, 200))))?;
    let code = v.get("code").map(value_i64).unwrap_or(0);
    if code != 0 {
        let msg = v
            .get("msg")
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Err(CheckinError::Business(code, msg));
    }
    let data = v
        .get("data")
        .filter(|d| d.is_object())
        .ok_or_else(|| CheckinError::Decode("check-in status missing data".into()))?;
    Ok(CheckinStatus {
        active: data.get("active").map(value_bool).unwrap_or(false),
        today_checked_in: data
            .get("today_checked_in")
            .map(value_bool)
            .unwrap_or(false),
        streak_days: data.get("streak_days").map(value_i64).unwrap_or(0),
        daily_credit: data.get("daily_credit").map(value_i64).unwrap_or(0),
        today_credit: data.get("today_credit").map(value_i64).unwrap_or(0),
        is_streak_day: data.get("is_streak_day").map(value_bool).unwrap_or(false),
        next_streak_day: data.get("next_streak_day").map(value_i64).unwrap_or(0),
        end_time: data
            .get("end_time")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        activity_name: data
            .get("activity_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
    })
}

/// Parse `daily-checkin`.
pub fn parse_checkin_claim(status: u16, body: &str) -> Result<CheckinOutcome, CheckinError> {
    if status == 401 {
        return Err(CheckinError::Unauthorized);
    }
    if !(200..300).contains(&status) {
        return Err(CheckinError::Http(status, truncate(body, 500)));
    }
    let v: Value = serde_json::from_str(body)
        .map_err(|_| CheckinError::Decode(format!("not json: {}", truncate(body, 200))))?;
    let code = v.get("code").map(value_i64).unwrap_or(-1);
    let msg = v
        .get("msg")
        .or_else(|| v.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    match code {
        0 => {
            let data = v
                .get("data")
                .filter(|d| d.is_object())
                .ok_or_else(|| CheckinError::Decode("check-in claim missing data".into()))?;
            Ok(CheckinOutcome::Claimed {
                credit: data.get("credit").map(value_i64).unwrap_or(0),
                streak_days: data.get("streak_days").map(value_i64).unwrap_or(0),
                is_streak_day: data.get("is_streak_day").map(value_bool).unwrap_or(false),
            })
        }
        1001 => Ok(CheckinOutcome::AlreadyClaimed),
        1002 => Ok(CheckinOutcome::NotEligible(if msg.is_empty() {
            "not eligible".into()
        } else {
            msg
        })),
        1003 => Ok(CheckinOutcome::Ended(if msg.is_empty() {
            "activity ended".into()
        } else {
            msg
        })),
        other => Ok(CheckinOutcome::Failed {
            code: other,
            msg: if msg.is_empty() {
                format!("check-in failed with code {other}")
            } else {
                msg
            },
        }),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    Paid,
    Free,
}

/// Request shape for one resource packages page.
#[derive(Debug, Clone, Default)]
pub struct PageReq {
    pub page_number: u32,
    pub page_size: u32,
    /// Local-date slice window for free packages (`YYYY-MM-DD HH:MM:SS`).
    pub slice_start: Option<String>,
    pub slice_end: Option<String>,
}

impl UpstreamClient {
    /// Build the shared billing/check-in request headers.
    fn billing_headers(
        &self,
        req: reqwest::RequestBuilder,
        token: &str,
        uid: &str,
        lang: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut req = req
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("User-Agent", &self.cfg.user_agent);
        if !uid.is_empty() {
            req = req.header("X-User-Id", uid);
        }
        if let Some(lang) = lang.filter(|s| !s.is_empty()) {
            req = req.header("Accept-Language", lang);
        }
        req
    }

    pub async fn billing_post(
        &self,
        url: &str,
        token: &str,
        uid: &str,
        lang: Option<&str>,
        body: &Value,
    ) -> Result<Value, CheckinError> {
        let req = self.billing_headers(self.http.post(url), token, uid, lang);
        let resp = req
            .json(body)
            .send()
            .await
            .map_err(|e| CheckinError::Http(0, format!("{e:#}")))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        if status == 401 {
            return Err(CheckinError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(CheckinError::Http(status, truncate(&text, 500)));
        }
        serde_json::from_str(&text)
            .map_err(|_| CheckinError::Decode(format!("not json: {}", truncate(&text, 200))))
    }

    pub async fn checkin_status(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
    ) -> Result<CheckinStatus, CheckinError> {
        let url = format!(
            "{}/v2/billing/meter/checkin-activity-status",
            Self::base(endpoint)
        );
        let req = self.billing_headers(self.http.post(&url), token, uid, None);
        let resp = req
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| CheckinError::Http(0, format!("{e:#}")))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        parse_checkin_status(status, &text)
    }

    pub async fn checkin_claim(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
    ) -> Result<CheckinOutcome, CheckinError> {
        let url = format!("{}/v2/billing/meter/daily-checkin", Self::base(endpoint));
        let req = self.billing_headers(self.http.post(&url), token, uid, None);
        let resp = req
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| CheckinError::Http(0, format!("{e:#}")))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        parse_checkin_claim(status, &text)
    }

    pub async fn resource_summary(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        lang: Option<&str>,
    ) -> Result<Value, CheckinError> {
        let url = format!(
            "{}/billing/meter/get-user-resource-summary",
            Self::base(endpoint)
        );
        self.billing_post(&url, token, uid, lang, &serde_json::json!({}))
            .await
    }

    pub async fn resource_packages_page(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        lang: Option<&str>,
        kind: PackageKind,
        page: &PageReq,
    ) -> Result<(Vec<Value>, u64), CheckinError> {
        let path = match kind {
            PackageKind::Paid => "get-user-resource-paid-packages",
            PackageKind::Free => "get-user-resource-free-packages",
        };
        let url = format!("{}/billing/meter/{path}", Self::base(endpoint));
        let codes: &[&str] = match kind {
            PackageKind::Paid => crate::credits::PAID_PACKAGE_CODES,
            PackageKind::Free => crate::credits::FREE_PACKAGE_CODES,
        };
        let mut body = serde_json::json!({
            "PageNumber": page.page_number.max(1),
            "PageSize": if page.page_size == 0 { 200 } else { page.page_size },
            "PackageCodes": codes,
            "Status": [0, 3],
        });
        if kind == PackageKind::Paid {
            body["NeedRenewInfo"] = Value::Bool(true);
        } else if let (Some(start), Some(end)) = (&page.slice_start, &page.slice_end) {
            body["SlicePeriodStartTime"] = Value::String(start.clone());
            body["SlicePeriodEndTime"] = Value::String(end.clone());
        }
        let resp = self.billing_post(&url, token, uid, lang, &body).await?;
        let data = resp
            .get("data")
            .filter(|d| d.is_object())
            .ok_or_else(|| CheckinError::Decode("resource packages missing data".into()))?;
        let accounts = data
            .get("Accounts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let total = data.get("TotalCount").map(value_i64).unwrap_or(0).max(0) as u64;
        Ok((accounts, total))
    }

    pub async fn enterprise_usage(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        enterprise_id: Option<&str>,
    ) -> Result<Value, CheckinError> {
        let url = format!(
            "{}/v2/billing/meter/get-enterprise-user-usage",
            Self::base(endpoint)
        );
        let mut req = self.billing_headers(self.http.post(&url), token, uid, None);
        if let Some(eid) = enterprise_id.filter(|s| !s.trim().is_empty()) {
            req = req
                .header("X-Enterprise-Id", eid)
                .header("X-Tenant-Id", eid);
        }
        let resp = req
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| CheckinError::Http(0, format!("{e:#}")))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        if status == 401 {
            return Err(CheckinError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(CheckinError::Http(status, truncate(&text, 500)));
        }
        serde_json::from_str(&text)
            .map_err(|_| CheckinError::Decode(format!("not json: {}", truncate(&text, 200))))
    }
}

pub fn parse_upstream_error(status: StatusCode, body: &str) -> (String, Option<String>) {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        let code = v.get("code").and_then(value_to_code).or_else(|| {
            v.get("error")
                .and_then(|e| e.get("code"))
                .and_then(value_to_code)
        });
        let msg = v
            .get("msg")
            .and_then(Value::as_str)
            .or_else(|| v.get("message").and_then(Value::as_str))
            .or_else(|| {
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
            })
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("upstream returned HTTP {}", status.as_u16()));
        return (msg, code);
    }
    (
        format!(
            "upstream returned HTTP {}: {}",
            status.as_u16(),
            truncate(body, 300)
        ),
        None,
    )
}

fn value_to_code(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToString::to_string)
        .or_else(|| value.as_i64().map(|v| v.to_string()))
        .or_else(|| value.as_u64().map(|v| v.to_string()))
}

pub fn is_retryable(status: StatusCode) -> bool {
    status == StatusCode::UNAUTHORIZED
        || status == StatusCode::FORBIDDEN
        || status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::BAD_GATEWAY
        || status == StatusCode::SERVICE_UNAVAILABLE
        || status == StatusCode::GATEWAY_TIMEOUT
        || status == StatusCode::PAYMENT_REQUIRED
        || status.is_server_error()
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_error_message_and_code() {
        let body = r#"{"code":"rate_limited","msg":"too many requests"}"#;
        let (message, code) = parse_upstream_error(StatusCode::TOO_MANY_REQUESTS, body);
        assert_eq!(message, "too many requests");
        assert_eq!(code.as_deref(), Some("rate_limited"));
    }

    #[test]
    fn parses_openai_style_error() {
        let body = r#"{"error":{"message":"invalid model","code":"model_not_found"}}"#;
        let (message, code) = parse_upstream_error(StatusCode::BAD_REQUEST, body);
        assert_eq!(message, "invalid model");
        assert_eq!(code.as_deref(), Some("model_not_found"));
    }

    #[test]
    fn falls_back_to_http_status() {
        let (message, code) = parse_upstream_error(StatusCode::BAD_GATEWAY, "<html>oops</html>");
        assert!(message.contains("502"));
        assert!(message.contains("oops"));
        assert!(code.is_none());
    }

    #[test]
    fn classifies_retryable_statuses() {
        assert!(is_retryable(StatusCode::UNAUTHORIZED));
        assert!(is_retryable(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(!is_retryable(StatusCode::BAD_REQUEST));
        assert!(!is_retryable(StatusCode::NOT_FOUND));
    }

    #[test]
    fn truncates_on_char_boundaries() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("你好世界", 2), "你好...");
    }
}

#[cfg(test)]
mod billing_tests {
    use super::*;

    fn status_body(extra: &str) -> String {
        format!(
            r#"{{"code":0,"msg":"ok","data":{{"active":true,"today_checked_in":false,"streak_days":3,"daily_credit":100,"today_credit":100,"is_streak_day":false,"next_streak_day":4,"end_time":"2026-12-31 23:59:59","activity_name":"Buddy 加油站"{extra}}}}}"#
        )
    }

    #[test]
    fn parse_status_ok() {
        let s = parse_checkin_status(200, &status_body("")).expect("status");
        assert!(s.active);
        assert!(!s.today_checked_in);
        assert_eq!(s.streak_days, 3);
        assert_eq!(s.daily_credit, 100);
        assert_eq!(s.end_time.as_deref(), Some("2026-12-31 23:59:59"));
        assert_eq!(s.activity_name.as_deref(), Some("Buddy 加油站"));
    }

    #[test]
    fn parse_status_inactive_and_checked_in() {
        let body = r#"{"code":0,"data":{"active":false,"today_checked_in":true}}"#;
        let s = parse_checkin_status(200, body).unwrap();
        assert!(!s.active);
        assert!(s.today_checked_in);
        assert_eq!(s.streak_days, 0);
    }

    #[test]
    fn parse_status_missing_data_and_non_json() {
        assert!(matches!(
            parse_checkin_status(200, r#"{"code":0,"msg":"ok"}"#),
            Err(CheckinError::Decode(_))
        ));
        assert!(matches!(
            parse_checkin_status(200, "<html>bad</html>"),
            Err(CheckinError::Decode(_))
        ));
        assert!(matches!(
            parse_checkin_status(401, r#"{"error":"invalid_token"}"#),
            Err(CheckinError::Unauthorized)
        ));
        assert!(matches!(
            parse_checkin_status(500, "oops"),
            Err(CheckinError::Http(500, _))
        ));
        assert!(matches!(
            parse_checkin_status(200, r#"{"code":-1,"msg":"boom"}"#),
            Err(CheckinError::Business(-1, _))
        ));
    }

    #[test]
    fn parse_claim_outcomes() {
        let ok = r#"{"code":0,"msg":"ok","data":{"credit":100,"streak_days":4,"is_streak_day":false,"credit_delayed":false,"message":""}}"#;
        match parse_checkin_claim(200, ok).unwrap() {
            CheckinOutcome::Claimed {
                credit,
                streak_days,
                is_streak_day,
            } => {
                assert_eq!(credit, 100);
                assert_eq!(streak_days, 4);
                assert!(!is_streak_day);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            parse_checkin_claim(200, r#"{"code":1001,"msg":"already claimed"}"#).unwrap(),
            CheckinOutcome::AlreadyClaimed
        ));
        assert!(matches!(
            parse_checkin_claim(200, r#"{"code":1002,"msg":"not eligible"}"#).unwrap(),
            CheckinOutcome::NotEligible(_)
        ));
        assert!(matches!(
            parse_checkin_claim(200, r#"{"code":1003,"msg":"event ended"}"#).unwrap(),
            CheckinOutcome::Ended(_)
        ));
        assert!(matches!(
            parse_checkin_claim(200, r#"{"code":-1,"msg":"oops"}"#).unwrap(),
            CheckinOutcome::Failed { code: -1, .. }
        ));
        assert!(matches!(
            parse_checkin_claim(401, r#"{"error":"invalid_token"}"#),
            Err(CheckinError::Unauthorized)
        ));
        assert!(matches!(
            parse_checkin_claim(200, r#"{"code":0}"#),
            Err(CheckinError::Decode(_))
        ));
    }

    #[test]
    fn parse_claim_delayed_credit_maps_like_success() {
        let ok = r#"{"code":0,"data":{"credit":100,"streak_days":1,"is_streak_day":true,"credit_delayed":true}}"#;
        assert!(matches!(
            parse_checkin_claim(200, ok).unwrap(),
            CheckinOutcome::Claimed { credit: 100, .. }
        ));
    }
}
