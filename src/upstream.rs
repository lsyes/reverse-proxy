use crate::config::UpstreamConfig;
use crate::conversation::ConversationIds;
use anyhow::{Context, Result};
use reqwest::{Method, Response, StatusCode};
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

#[derive(Debug, Clone)]
pub struct SigninSmsResult {
    pub status: String,
    pub retry_after: Option<i64>,
    pub captcha_app_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LoginToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
    pub refresh_expires_in: Option<i64>,
    pub enterprise_id: Option<String>,
}

fn json_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn signin_base(cfg: &UpstreamConfig) -> String {
    format!(
        "{}/auth-v2/realms/copilot/signin",
        cfg.login_endpoint.trim_end_matches('/')
    )
}

fn signin_error(status: StatusCode, body: &str) -> anyhow::Error {
    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let detail = parsed
        .get("error_description")
        .and_then(Value::as_str)
        .or_else(|| parsed.get("message").and_then(Value::as_str))
        .or_else(|| parsed.get("msg").and_then(Value::as_str))
        .map(ToString::to_string)
        .unwrap_or_else(|| truncate(body, 300));
    anyhow::anyhow!("signin HTTP {}: {}", status.as_u16(), detail)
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

    /// Identity headers every request from the official desktop client carries
    /// (the `client-identity` / `User-AgentHttpInterceptor` pair).
    fn client_identity(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.header("X-Product", &self.cfg.product_type)
            .header("X-Product-Version", &self.cfg.product_version)
            .header("X-Client-Version", &self.cfg.product_version)
            .header("X-Client-Platform", &self.cfg.client_platform)
            .header("X-Client-Product", &self.cfg.client_product)
            .header("X-IDE-Type", &self.cfg.ide_type)
            .header("X-IDE-Name", &self.cfg.ide_name)
            .header("X-IDE-Version", &self.cfg.product_version)
            .header("User-Agent", &self.cfg.user_agent)
    }

    /// The gateway header set (`applyGatewayHeaders`): conversation ids,
    /// agent purpose/runtime, private-data flag and W3C/B3 tracing.
    fn gateway_headers(
        &self,
        req: reqwest::RequestBuilder,
        model: &str,
        conversation: &ConversationIds,
    ) -> reqwest::RequestBuilder {
        let req = self
            .client_identity(req)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("X-Model-ID", model)
            .header("X-Request-ID", &conversation.message_id)
            .header(
                "X-Agent-Intent",
                conversation.agent_intent.as_deref().unwrap_or("craft"),
            )
            .header(
                "X-Agent-Type",
                conversation.agent_type.as_deref().unwrap_or("main"),
            )
            .header(
                "X-Agent-Purpose",
                conversation
                    .agent_purpose
                    .as_deref()
                    .unwrap_or("conversation"),
            )
            .header(
                "X-Agent-Runtime",
                conversation
                    .agent_runtime
                    .as_deref()
                    .unwrap_or("local-agent"),
            )
            .header("X-Private-Data", "true")
            .header("X-CodeBuddy-Request", "1")
            .header("traceparent", conversation.traceparent())
            .header("b3", conversation.b3())
            .header("X-B3-TraceId", &conversation.trace_id)
            .header("X-B3-SpanId", &conversation.span_id)
            .header("X-B3-ParentSpanId", &conversation.parent_span_id)
            .header("X-B3-Sampled", "1")
            .header("X-Trace-ID", &conversation.trace_id)
            .header("X-Conversation-ID", &conversation.conversation_id)
            .header("X-Conversation-Request-ID", &conversation.request_id)
            .header("X-Conversation-Message-ID", &conversation.message_id);
        let mut req = req;
        if let Some(value) = &conversation.root_request_id {
            req = req.header("X-Root-Request-ID", value);
        }
        if let Some(value) = &conversation.parent_conversation_id {
            req = req.header("X-Parent-Conversation-ID", value);
        }
        if let Some(value) = &conversation.compaction {
            req = req.header("X-Compaction", value);
        }
        if let Some(value) = &conversation.context_compacted {
            req = req.header("X-Context-Compacted", value);
        }
        req
    }

    /// Send an authenticated JSON request to any `/v2` or `/v3` upstream
    /// endpoint with the same identity header set the official client uses.
    #[allow(clippy::too_many_arguments)]
    pub async fn authed_json(
        &self,
        method: Method,
        endpoint: &str,
        token: &str,
        uid: &str,
        enterprise_id: Option<&str>,
        domain: Option<&str>,
        path: &str,
        query: &[(String, String)],
        conversation: Option<&ConversationIds>,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value)> {
        let url = format!("{}{}", Self::base(endpoint), path);
        let mut req = self
            .http
            .request(method, &url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("X-Agent-Intent", "craft")
            .header("X-Agent-Purpose", "conversation")
            .header("X-Agent-Runtime", "local-agent")
            .header("X-Private-Data", "true");
        req = self.client_identity(req);
        if !uid.is_empty() {
            req = req.header("X-User-Id", uid);
        }
        if let Some(eid) = enterprise_id.filter(|s| !s.trim().is_empty()) {
            req = req
                .header("X-Enterprise-Id", eid)
                .header("X-Tenant-Id", eid);
        }
        if let Some(domain) = domain.filter(|s| !s.trim().is_empty()) {
            req = req.header("X-Domain", domain);
        }
        if let Some(conversation) = conversation {
            req = req
                .header("X-Conversation-ID", &conversation.conversation_id)
                .header("X-Conversation-Request-ID", &conversation.request_id)
                .header("X-Conversation-Message-ID", &conversation.message_id);
        }
        if !query.is_empty() {
            req = req.query(query);
        }
        req = match body {
            Some(body) => req.header("Content-Type", "application/json").json(body),
            None => req,
        };
        let resp = req
            .send()
            .await
            .with_context(|| format!("sending upstream request {path}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let value = serde_json::from_str::<Value>(&text)
            .unwrap_or_else(|_| serde_json::json!({"code": -1, "msg": truncate(&text, 300)}));
        Ok((status, value))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn chat(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        enterprise_id: Option<&str>,
        domain: Option<&str>,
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
            .header("Accept", "text/event-stream");
        req = self.gateway_headers(req, model, conversation);
        req = req.json(body);
        if !uid.is_empty() {
            req = req.header("X-User-Id", uid);
        }
        if let Some(eid) = enterprise_id.filter(|s| !s.trim().is_empty()) {
            req = req
                .header("X-Enterprise-Id", eid)
                .header("X-Tenant-Id", eid);
        }
        if let Some(domain) = domain.filter(|s| !s.trim().is_empty()) {
            req = req.header("X-Domain", domain);
        }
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
            .header("X-Product", &self.cfg.product_type)
            .header("X-Client-Version", &self.cfg.product_version)
            .header("X-Client-Platform", &self.cfg.client_platform)
            .header("X-Client-Product", &self.cfg.client_product)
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

    // ----------------------------------------------------- web sign-in (QR/SMS)

    fn signin_request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let base = self.cfg.login_endpoint.trim_end_matches('/');
        self.http
            .request(method, format!("{}{}", signin_base(&self.cfg), path))
            .header("Accept", "application/json")
            .header("Origin", base)
            .header("Referer", format!("{base}/login/"))
            .header("User-Agent", &self.cfg.user_agent)
    }

    async fn signin_json(&self, response: Response) -> Result<Value> {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(signin_error(status, &text));
        }
        serde_json::from_str(&text)
            .with_context(|| format!("signin response is not json: {}", truncate(&text, 300)))
    }

    /// Start a phone-number sign-in session. Returns the opaque `session_state`.
    pub async fn signin_phone_start(&self) -> Result<String> {
        let v = self
            .signin_json(
                self.signin_request(Method::GET, "/phone/login")
                    .query(&[("platform", "web")])
                    .send()
                    .await
                    .context("starting phone sign-in")?,
            )
            .await?;
        v.get("session_state")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .ok_or_else(|| anyhow::anyhow!("phone sign-in response missing session_state"))
    }

    pub async fn signin_phone_send_sms(
        &self,
        session_state: &str,
        phone: &str,
    ) -> Result<SigninSmsResult> {
        let response = self
            .signin_request(Method::POST, "/phone/sms")
            .json(&serde_json::json!({
                "session_state": session_state,
                "phone": phone,
            }))
            .send()
            .await
            .context("sending sign-in sms")?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let error = v.get("error").and_then(Value::as_str).unwrap_or("");
        let state = v.get("status").and_then(Value::as_str).unwrap_or("");
        if error == "captcha_required" || state == "captcha_required" {
            return Ok(SigninSmsResult {
                status: "captcha_required".into(),
                retry_after: None,
                captcha_app_id: v
                    .get("captcha_appid")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            });
        }
        if !status.is_success() {
            return Err(signin_error(status, &text));
        }
        match state {
            "ok" | "cooldown" => Ok(SigninSmsResult {
                status: state.to_string(),
                retry_after: v.get("retry_after").and_then(json_i64),
                captcha_app_id: None,
            }),
            _ => Err(anyhow::anyhow!(
                "unexpected sms response: {}",
                truncate(&text, 300)
            )),
        }
    }

    pub async fn signin_phone_verify(
        &self,
        session_state: &str,
        phone: &str,
        code: &str,
    ) -> Result<Value> {
        self.signin_json(
            self.signin_request(Method::POST, "/phone/verify")
                .json(&serde_json::json!({
                    "session_state": session_state,
                    "phone": phone,
                    "sms_code": code,
                    "skip_enterprise": true,
                }))
                .send()
                .await
                .context("verifying sign-in sms")?,
        )
        .await
    }

    pub async fn signin_phone_confirm(
        &self,
        session_state: &str,
        confirm_token: &str,
    ) -> Result<Value> {
        self.signin_json(
            self.signin_request(Method::POST, "/phone/confirm")
                .json(&serde_json::json!({
                    "session_state": session_state,
                    "confirm_token": confirm_token,
                    "skip_enterprise": true,
                }))
                .send()
                .await
                .context("confirming phone sign-in")?,
        )
        .await
    }

    /// Exchange the one-time sign-in ticket for the WorkBuddy token pair.
    pub async fn signin_finalize(&self, session_state: &str, ticket: &str) -> Result<LoginToken> {
        let v = self
            .signin_json(
                self.signin_request(Method::GET, "/finalize")
                    .query(&[
                        ("ticket", ticket),
                        ("response_type", "token"),
                        ("session_state", session_state),
                        ("mfa_required", "true"),
                    ])
                    .send()
                    .await
                    .context("finalizing sign-in")?,
            )
            .await?;
        let body = v.get("data").unwrap_or(&v);
        let access_token = body
            .get("access_token")
            .or_else(|| body.get("accessToken"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(access_token) = access_token else {
            let reason = body
                .get("reason")
                .and_then(Value::as_str)
                .or_else(|| v.get("error_description").and_then(Value::as_str))
                .unwrap_or("sign-in did not return a token");
            anyhow::bail!("{reason}");
        };
        Ok(LoginToken {
            access_token: access_token.to_string(),
            refresh_token: body
                .get("refresh_token")
                .or_else(|| body.get("refreshToken"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            expires_in: body
                .get("expires_in")
                .or_else(|| body.get("expiresIn"))
                .and_then(json_i64),
            refresh_expires_in: body
                .get("refresh_expires_in")
                .or_else(|| body.get("refreshExpiresIn"))
                .and_then(json_i64),
            enterprise_id: body
                .get("enterprise_id")
                .or_else(|| body.get("enterpriseId"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string),
        })
    }

    fn plugin_request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let endpoint = self.cfg.endpoint.trim_end_matches('/');
        self.http
            .request(method, format!("{endpoint}{path}"))
            .header("Accept", "application/json")
            .header("X-No-Authorization", "true")
            .header("X-No-User-Id", "true")
            .header("X-No-Enterprise-Id", "true")
            .header("X-No-Department-Info", "true")
            .header("X-Product-Version", &self.cfg.product_version)
            .header("X-Product", &self.cfg.product_type)
            .header("X-IDE-Type", &self.cfg.ide_type)
            .header("X-IDE-Name", &self.cfg.ide_name)
            .header("X-IDE-Version", &self.cfg.product_version)
            .header("X-Client-Version", &self.cfg.product_version)
            .header("X-Client-Platform", &self.cfg.client_platform)
            .header("X-Client-Product", &self.cfg.client_product)
            .header("User-Agent", &self.cfg.user_agent)
    }

    /// Ask the API for a pending external-login request. The returned `authUrl`
    /// opens the official WorkBuddy login page (WeChat QR + phone SMS); once
    /// the user finishes there, the page hands the token off to this `state`.
    pub async fn plugin_auth_state(&self) -> Result<(String, String)> {
        let response = self
            .plugin_request(Method::POST, "/v2/plugin/auth/state?platform=workbuddy")
            .json(&serde_json::json!({}))
            .send()
            .await
            .context("starting external login")?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!(
                "login state HTTP {}: {}",
                status.as_u16(),
                truncate(&text, 300)
            );
        }
        let v: Value = serde_json::from_str(&text).with_context(|| {
            format!("login state response is not json: {}", truncate(&text, 300))
        })?;
        let data = v.get("data").cloned().unwrap_or(Value::Null);
        let state = data
            .get("state")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("login state response missing state"))?;
        let mut auth_url = data
            .get("authUrl")
            .or_else(|| data.get("auth_url"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("login state response missing authUrl"))?
            .to_string();
        // The desktop app appends its version so the login page picks the
        // matching client build. Keep the same shape here.
        if let Ok(mut url) = reqwest::Url::parse(&auth_url) {
            if !url.query_pairs().any(|(k, _)| k == "version") {
                url.query_pairs_mut()
                    .append_pair("version", &self.cfg.product_version);
                auth_url = url.to_string();
            }
        }
        Ok((state.to_string(), auth_url))
    }

    /// Poll the pending external-login request. `Ok(None)` means the user has
    /// not finished logging in yet (upstream code 11217).
    pub async fn plugin_auth_token(&self, state: &str) -> Result<Option<LoginToken>> {
        let response = self
            .plugin_request(Method::GET, "/v2/plugin/auth/token")
            .query(&[("state", state)])
            .send()
            .await
            .context("polling external login")?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!(
                "login poll HTTP {}: {}",
                status.as_u16(),
                truncate(&text, 300)
            );
        }
        let v: Value = serde_json::from_str(&text).with_context(|| {
            format!("login poll response is not json: {}", truncate(&text, 300))
        })?;
        if v.get("code").and_then(Value::as_i64) == Some(11217) {
            return Ok(None);
        }
        let body = v.get("data").unwrap_or(&v);
        let access = body
            .get("accessToken")
            .or_else(|| body.get("access_token"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(access) = access else {
            let msg = v
                .get("msg")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("login poll did not return a token");
            anyhow::bail!("{msg}");
        };
        Ok(Some(LoginToken {
            access_token: access.to_string(),
            refresh_token: body
                .get("refreshToken")
                .or_else(|| body.get("refresh_token"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            expires_in: body
                .get("expiresIn")
                .or_else(|| body.get("expires_in"))
                .and_then(json_i64),
            refresh_expires_in: body
                .get("refreshExpiresIn")
                .or_else(|| body.get("refresh_expires_in"))
                .and_then(json_i64),
            enterprise_id: body
                .get("enterpriseId")
                .or_else(|| body.get("enterprise_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string),
        }))
    }

    /// Read the account list for a freshly issued access token. The account
    /// list is only used to recover a friendly display name; callers fall back
    /// to the token claims when this fails.
    pub async fn fetch_login_accounts(&self, access_token: &str) -> Result<Value> {
        let endpoint = self.cfg.endpoint.trim_end_matches('/');
        let url = format!("{endpoint}/v2/plugin/accounts");
        let mut req = self
            .http
            .get(&url)
            .header("Authorization", format!("Bearer {access_token}"))
            .header("Accept", "application/json")
            .header("X-Product-Version", &self.cfg.product_version)
            .header("X-Product", &self.cfg.product_type)
            .header("X-IDE-Type", &self.cfg.ide_type)
            .header("X-IDE-Name", &self.cfg.ide_name)
            .header("X-IDE-Version", &self.cfg.product_version)
            .header("X-Client-Version", &self.cfg.product_version)
            .header("X-Client-Platform", &self.cfg.client_platform)
            .header("X-Client-Product", &self.cfg.client_product)
            .header("X-No-User-Id", "true")
            .header("X-No-Enterprise-Id", "true")
            .header("X-No-Department-Info", "true")
            .header("User-Agent", &self.cfg.user_agent);
        if let Ok(base) = reqwest::Url::parse(&self.cfg.login_endpoint) {
            if let Some(host) = base.host_str() {
                req = req.header("X-Domain", host);
            }
        }
        let resp = req.send().await.context("fetching login accounts")?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!(
                "login accounts HTTP {}: {}",
                status.as_u16(),
                truncate(&text, 300)
            );
        }
        serde_json::from_str(&text).with_context(|| {
            format!(
                "login accounts response is not json: {}",
                truncate(&text, 300)
            )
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
            .header("X-Client-Version", &self.cfg.product_version)
            .header("X-Client-Platform", &self.cfg.client_platform)
            .header("X-Client-Product", &self.cfg.client_product)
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

    /// Fetch the remote WorkBuddy product configuration (`GET /v3/config`).
    ///
    /// This is the document the official desktop client merges over its
    /// bundled catalogue: model `reasoning` blocks, `contextWindow`, tags and
    /// product features all come from here.
    pub async fn product_config(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        repos: &[String],
    ) -> Result<Value> {
        let query: Vec<(String, String)> = repos
            .iter()
            .map(|repo| ("repos[]".to_string(), repo.clone()))
            .collect();
        let (status, v) = self
            .authed_json(
                Method::GET,
                endpoint,
                token,
                uid,
                None,
                None,
                "/v3/config",
                &query,
                None,
                None,
            )
            .await?;
        if !status.is_success() {
            anyhow::bail!(
                "product config HTTP {}: {}",
                status.as_u16(),
                truncate(&v.to_string(), 400)
            );
        }
        Ok(v)
    }

    /// Query one WorkBuddy feature flag (`GET /v2/feature-flag/api/feature-flags/check`).
    pub async fn feature_flag_check(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        ename: &str,
        custom_value: Option<&str>,
    ) -> Result<bool> {
        let mut query = vec![("ename".to_string(), ename.to_string())];
        if let Some(value) = custom_value.filter(|s| !s.is_empty()) {
            query.push(("custom_value".to_string(), value.to_string()));
        }
        let (status, v) = self
            .authed_json(
                Method::GET,
                endpoint,
                token,
                uid,
                None,
                None,
                "/v2/feature-flag/api/feature-flags/check",
                &query,
                None,
                None,
            )
            .await?;
        if !status.is_success() {
            anyhow::bail!(
                "feature flag HTTP {}: {}",
                status.as_u16(),
                truncate(&v.to_string(), 400)
            );
        }
        Ok(v.get("data")
            .and_then(|d| d.get("hit"))
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    /// `POST /v2/chat/queue/status`.
    #[allow(clippy::too_many_arguments)]
    pub async fn queue_status(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        enterprise_id: Option<&str>,
        domain: Option<&str>,
        model: &str,
        conversation: &ConversationIds,
    ) -> Result<Value> {
        let body = serde_json::json!({"model": model});
        let (status, v) = self
            .authed_json(
                Method::POST,
                endpoint,
                token,
                uid,
                enterprise_id,
                domain,
                "/v2/chat/queue/status",
                &[],
                Some(conversation),
                Some(&body),
            )
            .await?;
        if !status.is_success() {
            anyhow::bail!(
                "queue status HTTP {}: {}",
                status.as_u16(),
                truncate(&v.to_string(), 400)
            );
        }
        if v.get("code").map(value_i64).unwrap_or(-1) != 0 {
            anyhow::bail!("queue status error: {}", truncate(&v.to_string(), 400));
        }
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// `POST /v2/chat/queue/cancel`.
    #[allow(clippy::too_many_arguments)]
    pub async fn queue_cancel(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        enterprise_id: Option<&str>,
        domain: Option<&str>,
        model: &str,
        conversation: &ConversationIds,
    ) -> Result<Value> {
        let body = serde_json::json!({"model": model});
        let (status, v) = self
            .authed_json(
                Method::POST,
                endpoint,
                token,
                uid,
                enterprise_id,
                domain,
                "/v2/chat/queue/cancel",
                &[],
                Some(conversation),
                Some(&body),
            )
            .await?;
        if !status.is_success() {
            anyhow::bail!(
                "queue cancel HTTP {}: {}",
                status.as_u16(),
                truncate(&v.to_string(), 400)
            );
        }
        Ok(v)
    }

    /// `POST /v2/chat/busy` — model busy levels for a batch of model ids.
    pub async fn chat_busy(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        models: &[String],
    ) -> Result<Value> {
        let body = serde_json::json!({"models": models});
        let (status, v) = self
            .authed_json(
                Method::POST,
                endpoint,
                token,
                uid,
                None,
                None,
                "/v2/chat/busy",
                &[],
                None,
                Some(&body),
            )
            .await?;
        if !status.is_success() {
            anyhow::bail!(
                "chat busy HTTP {}: {}",
                status.as_u16(),
                truncate(&v.to_string(), 400)
            );
        }
        Ok(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
    }

    /// `POST /v2/chat/prediction` — predicted credit usage for the first round.
    #[allow(clippy::too_many_arguments)]
    pub async fn chat_prediction(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        enterprise_id: Option<&str>,
        domain: Option<&str>,
        body: &Value,
        conversation: &ConversationIds,
    ) -> Result<Value> {
        let (status, v) = self
            .authed_json(
                Method::POST,
                endpoint,
                token,
                uid,
                enterprise_id,
                domain,
                "/v2/chat/prediction",
                &[],
                Some(conversation),
                Some(body),
            )
            .await?;
        if !status.is_success() {
            anyhow::bail!(
                "prediction HTTP {}: {}",
                status.as_u16(),
                truncate(&v.to_string(), 400)
            );
        }
        if v.get("code").map(value_i64).unwrap_or(-1) != 0 {
            anyhow::bail!("prediction error: {}", truncate(&v.to_string(), 400));
        }
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// `POST /v2/chat/decisions` — structured predicate/choice/score questions.
    #[allow(clippy::too_many_arguments)]
    pub async fn chat_decisions(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        enterprise_id: Option<&str>,
        domain: Option<&str>,
        body: &Value,
        conversation: &ConversationIds,
    ) -> Result<Value> {
        let (status, v) = self
            .authed_json(
                Method::POST,
                endpoint,
                token,
                uid,
                enterprise_id,
                domain,
                "/v2/chat/decisions",
                &[],
                Some(conversation),
                Some(body),
            )
            .await?;
        if !status.is_success() {
            anyhow::bail!(
                "decisions HTTP {}: {}",
                status.as_u16(),
                truncate(&v.to_string(), 400)
            );
        }
        if let Some(code) = v.get("code").map(value_i64) {
            if code != 0 {
                anyhow::bail!("decisions error: {}", truncate(&v.to_string(), 400));
            }
        }
        Ok(v)
    }

    /// `POST /v2/plugin/auth/logout` — revoke the server-side session.
    pub async fn plugin_logout(&self, refresh_token: &str) -> Result<Value> {
        let endpoint = self.cfg.endpoint.trim_end_matches('/');
        let resp = self
            .http
            .post(format!("{endpoint}/v2/plugin/auth/logout"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("X-Refresh-Token", refresh_token)
            .header("X-Auth-Refresh-Source", "plugin")
            .header("X-No-Authorization", "true")
            .header("X-No-User-Id", "true")
            .header("X-No-Enterprise-Id", "true")
            .header("X-No-Department-Info", "true")
            .header("X-Product-Version", &self.cfg.product_version)
            .header("X-Product", &self.cfg.product_type)
            .header("X-IDE-Type", &self.cfg.ide_type)
            .header("X-IDE-Name", &self.cfg.ide_name)
            .header("X-IDE-Version", &self.cfg.product_version)
            .header("X-Client-Version", &self.cfg.product_version)
            .header("X-Client-Platform", &self.cfg.client_platform)
            .header("X-Client-Product", &self.cfg.client_product)
            .header("User-Agent", &self.cfg.user_agent)
            .json(&serde_json::json!({}))
            .send()
            .await
            .context("revoking upstream session")?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!("logout HTTP {}: {}", status.as_u16(), truncate(&text, 300));
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// `POST /v2/plugin/device/auth/code` — browser one-time login code.
    ///
    /// Returns `{deviceCode, expiresIn}` plus the `/console/client-login` URL
    /// the desktop opens. The login page hands the session back to whichever
    /// desktop process requested the code, so this is only useful paired with
    /// the existing handoff/state flow in the console.
    pub async fn device_auth_code(&self, target: &str) -> Result<Value> {
        let endpoint = self.cfg.endpoint.trim_end_matches('/');
        let resp = self
            .http
            .post(format!("{endpoint}/v2/plugin/device/auth/code"))
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("X-No-Authorization", "true")
            .header("X-No-User-Id", "true")
            .header("X-No-Enterprise-Id", "true")
            .header("X-No-Department-Info", "true")
            .header("X-Product-Version", &self.cfg.product_version)
            .header("X-Product", &self.cfg.product_type)
            .header("X-Client-Version", &self.cfg.product_version)
            .header("X-Client-Platform", &self.cfg.client_platform)
            .header("X-Client-Product", &self.cfg.client_product)
            .header("X-IDE-Type", &self.cfg.ide_type)
            .header("X-IDE-Name", &self.cfg.ide_name)
            .header("X-IDE-Version", &self.cfg.product_version)
            .header("User-Agent", &self.cfg.user_agent)
            .json(&serde_json::json!({}))
            .send()
            .await
            .context("requesting device login code")?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!(
                "device login HTTP {}: {}",
                status.as_u16(),
                truncate(&text, 300)
            );
        }
        let v: Value = serde_json::from_str(&text).with_context(|| {
            format!(
                "device login response is not json: {}",
                truncate(&text, 300)
            )
        })?;
        if let Some(code) = v.get("code").and_then(value_to_code) {
            if code != "0" {
                anyhow::bail!(
                    "device login error {}: {}",
                    code,
                    v.get("msg").and_then(Value::as_str).unwrap_or("unknown")
                );
            }
        }
        let data = v.get("data").cloned().unwrap_or(Value::Null);
        let device_code = data
            .get("deviceCode")
            .or_else(|| data.get("device_code"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("device login response missing deviceCode"))?;
        let mut base = self.cfg.login_endpoint.trim_end_matches('/').to_string();
        if let Ok(url) = reqwest::Url::parse(&self.cfg.login_endpoint) {
            base = url.origin().ascii_serialization();
        }
        let mut url = reqwest::Url::parse(&format!("{base}/console/client-login"))
            .context("building client-login URL")?;
        url.query_pairs_mut()
            .append_pair("code", device_code)
            .append_pair("target", target);
        Ok(serde_json::json!({
            "device_code": device_code,
            "expires_in": data.get("expiresIn").or_else(|| data.get("expires_in")).cloned().unwrap_or(Value::Null),
            "target": target,
            "url": url.to_string(),
            "raw": v,
        }))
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
            .header("Accept", "application/json");
        req = self.client_identity(req);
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

/// A WorkBuddy capacity-queue rejection (6020/6021/6022).
#[derive(Debug, Clone, PartialEq)]
pub struct QueueError {
    pub code: i64,
    pub message: String,
    /// Seconds, normalized from the client's seconds-or-milliseconds field.
    pub retry_after: Option<u64>,
    pub data: Value,
}

impl QueueError {
    pub fn into_api_error(self) -> crate::error::ApiError {
        crate::error::ApiError::queue(self.code, self.message, self.retry_after, Some(self.data))
    }
}

/// Normalize `retry_after`: the client treats a value below 1000 as seconds
/// and anything larger as milliseconds.
pub fn normalize_retry_after(value: &Value) -> Option<u64> {
    let raw = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let secs = if raw >= 1000.0 { raw / 1000.0 } else { raw };
    Some(secs.ceil().max(1.0) as u64)
}

/// Recognize a capacity-queue business response. The client reads either a
/// top-level `code` or `error.code` and takes the queue fields from
/// `data[.data]`.
pub fn parse_queue_error(body: &Value) -> Option<QueueError> {
    let code = body
        .get("code")
        .and_then(value_to_code)
        .or_else(|| {
            body.get("error")
                .and_then(|e| e.get("code"))
                .and_then(value_to_code)
        })
        .and_then(|c| c.parse::<i64>().ok())?;
    if !(6020..=6022).contains(&code) {
        return None;
    }
    let data_value = body
        .get("data")
        .filter(|d| !d.is_null())
        .cloned()
        .or_else(|| {
            body.get("error")
                .and_then(|e| e.get("data"))
                .filter(|d| !d.is_null())
                .cloned()
        });
    // Some payloads wrap the queue object one level deeper (`data.data`).
    let data = data_value
        .as_ref()
        .and_then(|d| d.get("data"))
        .filter(|d| d.is_object())
        .cloned()
        .or(data_value)
        .unwrap_or_else(|| serde_json::json!({}));
    let message = body
        .get("msg")
        .or_else(|| body.get("message"))
        .or_else(|| body.get("error").and_then(|e| e.get("message")))
        .and_then(Value::as_str)
        .unwrap_or(match code {
            6020 => "model capacity queue: waiting",
            6021 => "model capacity queue is full",
            _ => "user concurrency/quota limit reached",
        })
        .to_string();
    let retry_after = data
        .get("retry_after")
        .or_else(|| data.get("retryAfter"))
        .and_then(normalize_retry_after);
    Some(QueueError {
        code,
        message,
        retry_after,
        data,
    })
}

/// Usage fields the WorkBuddy 5.11.8 gateway adds on top of the standard
/// prompt/completion counters.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UsageMetrics {
    pub credit: Option<f64>,
    pub cache_hit_tokens: u64,
    pub cache_miss_tokens: u64,
    pub cache_write_tokens: u64,
}

fn u64_flexible(value: Option<&Value>) -> u64 {
    let Some(value) = value else {
        return 0;
    };
    value
        .as_u64()
        .or_else(|| value.as_i64().map(|v| v.max(0) as u64))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        .unwrap_or(0)
}

fn f64_flexible(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .filter(|v| v.is_finite())
}

/// Read `credit` and the prompt-cache counters from an upstream `usage` object.
///
/// The gateway has used both flat names (`prompt_cache_hit_tokens`) and
/// details containers (`prompt_tokens_details.cached_tokens`,
/// `inputTokensDetails`), so both shapes are accepted.
pub fn usage_metrics(usage: Option<&Value>) -> UsageMetrics {
    let Some(usage) = usage else {
        return UsageMetrics::default();
    };
    // The gateway has used both `prompt_tokens_details` and
    // `inputTokensDetails`, sometimes only one of them, so both are consulted.
    let detail_objects: Vec<&Value> = ["prompt_tokens_details", "inputTokensDetails"]
        .iter()
        .filter_map(|key| usage.get(*key))
        .collect();
    let nested = |names: &[&str]| -> Option<&Value> {
        names.iter().find_map(|name| {
            usage
                .get(*name)
                .or_else(|| detail_objects.iter().find_map(|details| details.get(*name)))
        })
    };
    let hit = nested(&[
        "prompt_cache_hit_tokens",
        "cache_hit_tokens",
        "cached_tokens",
    ]);
    let miss = nested(&["prompt_cache_miss_tokens", "cache_miss_tokens"]);
    let write = nested(&["prompt_cache_write_tokens", "cache_write_tokens"]);
    UsageMetrics {
        credit: f64_flexible(usage.get("credit")),
        cache_hit_tokens: u64_flexible(hit),
        cache_miss_tokens: u64_flexible(miss),
        cache_write_tokens: u64_flexible(write),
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
    fn detects_capacity_queue_codes_and_normalizes_retry_after() {
        let waiting = serde_json::json!({
            "code": 6020,
            "msg": "queued",
            "data": {
                "model": "deepseek-v4.1-flash",
                "queue_position": 3,
                "queue_size": 20,
                "estimated_wait": 12,
                "retry_after": 5,
                "client_user_type": "personal"
            }
        });
        let err = parse_queue_error(&waiting).expect("queue error");
        assert_eq!(err.code, 6020);
        assert_eq!(err.retry_after, Some(5));
        assert_eq!(err.data["queue_position"], 3);

        let millis = serde_json::json!({"code": 6020, "data": {"retry_after": 2500}});
        assert_eq!(parse_queue_error(&millis).unwrap().retry_after, Some(3));

        let wrapped = serde_json::json!({"code": 6021, "data": {"data": {"queue_size": 50}}});
        let full = parse_queue_error(&wrapped).expect("wrapped queue error");
        assert_eq!(full.code, 6021);
        assert_eq!(full.data["queue_size"], 50);

        let limit = serde_json::json!({"error": {"code": "6022"}});
        assert_eq!(parse_queue_error(&limit).unwrap().code, 6022);

        let other = serde_json::json!({"code": 429, "msg": "rate limited"});
        assert!(parse_queue_error(&other).is_none());
    }

    #[test]
    fn extracts_credit_and_prompt_cache_usage() {
        let usage = serde_json::json!({
            "prompt_tokens": 100,
            "completion_tokens": 10,
            "credit": 1.25,
            "prompt_cache_hit_tokens": 60,
            "prompt_cache_miss_tokens": 30,
            "prompt_cache_write_tokens": 10
        });
        let metrics = usage_metrics(Some(&usage));
        assert_eq!(metrics.credit, Some(1.25));
        assert_eq!(metrics.cache_hit_tokens, 60);
        assert_eq!(metrics.cache_miss_tokens, 30);
        assert_eq!(metrics.cache_write_tokens, 10);

        let details = serde_json::json!({
            "prompt_tokens_details": {"cached_tokens": 7},
            "inputTokensDetails": {"cache_write_tokens": 2},
            "credit": "0.5"
        });
        let metrics = usage_metrics(Some(&details));
        assert_eq!(metrics.credit, Some(0.5));
        assert_eq!(metrics.cache_hit_tokens, 7);
        assert_eq!(metrics.cache_write_tokens, 2);
        assert_eq!(usage_metrics(None).credit, None);
    }

    #[tokio::test]
    async fn chat_requests_carry_desktop_5_11_8_identity_headers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock upstream");
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            String::from_utf8_lossy(&buf).to_string()
        });

        let cfg = UpstreamConfig {
            endpoint: format!("http://{addr}"),
            ..UpstreamConfig::default()
        };
        let client = UpstreamClient::new(cfg).expect("client");
        let conversation = ConversationIds::from_request(
            &{
                let mut map = axum::http::HeaderMap::new();
                map.insert("x-compaction", "auto".parse().unwrap());
                map.insert("x-agent-purpose", "compaction".parse().unwrap());
                map
            },
            &serde_json::json!({}),
        );
        let body = serde_json::json!({"model": "auto", "messages": []});
        let resp = client
            .chat(
                &format!("http://{addr}"),
                "token",
                "uid-1",
                Some("ent-1"),
                Some("www.workbuddy.cn"),
                "deepseek-v4.1-flash",
                &body,
                &conversation,
            )
            .await
            .expect("chat request");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let raw = server.await.expect("server task");
        let lower = raw.to_lowercase();
        assert!(
            lower.contains("user-agent: workbuddy/5.11.8 workbuddy/5.11.8 cli/2.176.0"),
            "{raw}"
        );
        assert!(lower.contains("x-product: saas"), "{raw}");
        assert!(lower.contains("x-product-version: 5.11.8"), "{raw}");
        assert!(lower.contains("x-client-version: 5.11.8"), "{raw}");
        assert!(lower.contains("x-client-platform: "), "{raw}");
        assert!(
            lower.contains("x-client-product: workbuddy-desktop"),
            "{raw}"
        );
        assert!(lower.contains("x-agent-purpose: compaction"), "{raw}");
        assert!(lower.contains("x-agent-runtime: local-agent"), "{raw}");
        assert!(lower.contains("x-private-data: true"), "{raw}");
        assert!(lower.contains("x-compaction: auto"), "{raw}");
        assert!(lower.contains("x-enterprise-id: ent-1"), "{raw}");
        assert!(lower.contains("x-domain: www.workbuddy.cn"), "{raw}");
        assert!(lower.contains("traceparent: 00-"), "{raw}");
        assert!(lower.contains("x-b3-traceid: "), "{raw}");
        assert!(
            lower.contains(&format!("x-b3-traceid: {}", conversation.trace_id)),
            "{raw}"
        );
    }

    #[tokio::test]
    async fn chat_queue_business_error_is_recognized_before_transport_failure() {
        // The gateway can answer HTTP 200 with a JSON queue envelope instead of
        // an SSE stream; the state layer has to surface it as a retryable 429
        // without rotating the account. This exercises the fast-fail shape.
        let queue = serde_json::json!({"code": 6020, "msg": "queued", "data": {"retry_after": 2, "queue_position": 1}});
        let parsed = parse_queue_error(&queue).expect("queue");
        let err = parsed.into_api_error();
        assert_eq!(err.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(err.code.as_deref(), Some("6020"));
        assert_eq!(err.retry_after(), Some(2));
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
