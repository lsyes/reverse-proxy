use crate::config::{expand_tilde, Config};
use crate::conversation::ConversationIds;
use crate::credits::{
    build_usage, parse_enterprise_usage, parse_summary, CreditResource, CreditsUsage,
};
use crate::error::ApiError;
pub use crate::store::now_ms;
use crate::store::{
    decode_jwt_claims, jwt_expires_at_ms, normalize_epoch_ms, Account, ApiKey, JwtClaims,
    RequestRecord, Settings, Store,
};
use crate::upstream::{
    is_retryable, parse_queue_error, parse_upstream_error, CheckinError, CheckinOutcome,
    PackageKind, PageReq, UpstreamClient,
};
use anyhow::{Context, Result};
use axum::http::StatusCode;
use futures_util::StreamExt;
use reqwest::Response;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

pub struct AppState {
    pub config: Config,
    pub data_dir: PathBuf,
    pub admin_token: String,
    pub store: RwLock<Store>,
    pub http: UpstreamClient,
    pub rr: AtomicUsize,
    pub models: RwLock<ModelCache>,
    refresh_lock: Mutex<()>,
    save_lock: Mutex<()>,
    dirty: AtomicBool,
    pub started_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ModelCache {
    pub fetched_at: i64,
    pub models: Vec<Value>,
    pub error: Option<String>,
    /// Product configuration and model metadata from `GET /v3/config`,
    /// merged by model id into the personal catalogue.
    pub remote_config: Option<Value>,
}

pub type SharedState = Arc<AppState>;

impl AppState {
    pub async fn new(config: Config, data_dir: PathBuf, admin_token: String) -> Result<Self> {
        let mut store = Store::load(&data_dir)?;
        // Only values that were explicitly present in config.toml / env override
        // the settings persisted by the admin UI.
        if let Some(v) = config.rotation.strategy.clone() {
            store.settings.rotation_strategy = v;
        }
        if let Some(v) = config.rotation.max_retries {
            store.settings.max_retries = v;
        }
        if let Some(v) = config.rotation.cooldown_secs {
            store.settings.cooldown_secs = v;
        }
        if let Some(v) = config.rotation.failure_cooldown_secs {
            store.settings.failure_cooldown_secs = v;
        }
        if let Some(v) = config.rotation.refresh_before_secs {
            store.settings.refresh_before_secs = v;
        }
        if let Some(v) = config.rotation.sync_local_auth {
            store.settings.sync_local_auth = v;
        }
        if let Some(v) = config.rotation.local_auth_path.clone() {
            store.settings.local_auth_path = v;
        }
        if let Some(v) = config.server.require_api_key {
            store.settings.require_api_key = v;
        }
        if let Some(v) = config.checkin.enabled {
            store.settings.checkin_enabled = v;
        }
        if let Some(v) = config.checkin.interval_secs {
            store.settings.checkin_interval_secs = v;
        }
        if let Some(v) = config.checkin.endpoint.clone() {
            store.settings.checkin_endpoint = Some(v).filter(|s| !s.trim().is_empty());
        }
        if let Some(v) = config.credits.interval_secs {
            store.settings.credits_refresh_interval_secs = v;
        }
        store.ensure_default_key();
        store.save(&data_dir)?;

        let http = UpstreamClient::new(config.upstream.clone())?;
        let state = Self {
            config,
            data_dir,
            admin_token,
            store: RwLock::new(store),
            http,
            rr: AtomicUsize::new(0),
            models: RwLock::new(ModelCache::default()),
            refresh_lock: Mutex::new(()),
            save_lock: Mutex::new(()),
            dirty: AtomicBool::new(false),
            started_at: now_ms(),
        };

        // First-run convenience: import the local WorkBuddy session if present.
        {
            let has_accounts = state.store.read().await.accounts.is_empty();
            if has_accounts {
                if let Err(e) = state.import_local_auth().await {
                    tracing::info!("local WorkBuddy auth not imported: {e:#}");
                }
            }
        }

        Ok(state)
    }

    pub async fn save_now(&self) {
        let _guard = self.save_lock.lock().await;
        let store = self.store.read().await;
        if let Err(e) = store.save(&self.data_dir) {
            tracing::error!("failed to persist state: {e:#}");
            self.dirty.store(true, Ordering::Relaxed);
            return;
        }
        self.dirty.store(false, Ordering::Relaxed);
    }

    pub async fn save_if_dirty(&self) {
        let _guard = self.save_lock.lock().await;
        if self.dirty.swap(false, Ordering::Relaxed) {
            let store = self.store.read().await;
            if let Err(e) = store.save(&self.data_dir) {
                tracing::error!("failed to persist state: {e:#}");
                self.dirty.store(true, Ordering::Relaxed);
            }
        }
    }

    pub async fn settings(&self) -> Settings {
        self.store.read().await.settings.clone()
    }

    /// Host of the configured web login endpoint (`www.workbuddy.cn` by
    /// default), sent as `X-Domain` when an account has no explicit domain.
    pub fn login_domain(&self) -> String {
        reqwest::Url::parse(&self.config.upstream.login_endpoint)
            .ok()
            .and_then(|u| u.host_str().map(ToString::to_string))
            .unwrap_or_else(|| "www.workbuddy.cn".into())
    }

    /// Resolve the model to send upstream. Requests may omit `model`; in that
    /// case the value configured in the admin UI is used (falling back to auto).
    pub async fn resolve_model(&self, requested: Option<&str>) -> String {
        if let Some(model) = requested.map(str::trim).filter(|m| !m.is_empty()) {
            return model.to_string();
        }
        let fallback = self.settings().await.default_model;
        let fallback = fallback.trim();
        if fallback.is_empty() {
            "auto".to_string()
        } else {
            fallback.to_string()
        }
    }

    // ---------------------------------------------------------------- accounts

    pub async fn accounts(&self) -> Vec<Account> {
        self.store.read().await.accounts.clone()
    }

    pub async fn account(&self, id: &str) -> Option<Account> {
        self.store
            .read()
            .await
            .accounts
            .iter()
            .find(|a| a.id == id || a.uid == id)
            .cloned()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn add_account(
        &self,
        name: String,
        access_token: String,
        refresh_token: Option<String>,
        uid: Option<String>,
        endpoint: Option<String>,
        weight: Option<u32>,
        enterprise_id: Option<String>,
        domain: Option<String>,
        is_oversea: Option<bool>,
    ) -> Account {
        let mut acc = Account::new(name, access_token);
        if let Some(uid) = uid.filter(|v| !v.trim().is_empty()) {
            acc.uid = uid;
        }
        if let Some(rt) = refresh_token.filter(|v| !v.trim().is_empty()) {
            acc.refresh_token = Some(rt);
        }
        if let Some(ep) = endpoint.filter(|v| !v.trim().is_empty()) {
            acc.endpoint = Some(ep);
        }
        if let Some(w) = weight {
            acc.weight = w.max(1);
        }
        if let Some(eid) = enterprise_id.filter(|v| !v.trim().is_empty()) {
            acc.enterprise_id = Some(eid);
        }
        if let Some(domain) = domain.filter(|v| !v.trim().is_empty()) {
            acc.domain = Some(domain.trim().to_string());
        }
        if let Some(v) = is_oversea {
            acc.is_oversea = v;
        }
        // Re-adding the same WorkBuddy account (same uid) should refresh its
        // credentials instead of creating a second, competing account entry.
        let mut store = self.store.write().await;
        let existing = if acc.uid.is_empty() {
            store
                .accounts
                .iter_mut()
                .find(|a| a.uid.is_empty() && a.access_token == acc.access_token)
        } else {
            store
                .accounts
                .iter_mut()
                .find(|a| !a.uid.is_empty() && a.uid == acc.uid)
        };
        if let Some(existing) = existing {
            existing.access_token = acc.access_token;
            if acc.refresh_token.is_some() {
                existing.refresh_token = acc.refresh_token;
            }
            existing.expires_at = acc.expires_at.or(existing.expires_at);
            if acc.endpoint.is_some() {
                existing.endpoint = acc.endpoint;
            }
            if weight.is_some() {
                existing.weight = acc.weight;
            }
            if acc.enterprise_id.is_some() {
                existing.enterprise_id = acc.enterprise_id.clone();
            }
            if acc.domain.is_some() {
                existing.domain = acc.domain.clone();
            }
            if is_oversea.is_some() {
                existing.is_oversea = acc.is_oversea;
            }
            existing.invalid = false;
            existing.cooldown_until = None;
            existing.last_error = None;
            let out = existing.clone();
            drop(store);
            self.save_now().await;
            return out;
        }
        store.accounts.push(acc.clone());
        drop(store);
        self.save_now().await;
        acc
    }

    pub async fn delete_account(&self, id: &str) -> bool {
        let mut store = self.store.write().await;
        let before = store.accounts.len();
        store.accounts.retain(|a| a.id != id && a.uid != id);
        let removed = store.accounts.len() != before;
        drop(store);
        if removed {
            self.save_now().await;
        }
        removed
    }

    /// Resolve the friendly display name for a fresh login from the token
    /// claims. The phone number is masked the same way the desktop shows it.
    fn login_display_name(claims: Option<&JwtClaims>) -> String {
        if let Some(c) = claims {
            if let Some(raw) = c
                .preferred_username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let digits: String = raw.chars().filter(|ch| ch.is_ascii_digit()).collect();
                let local = if digits.len() == 13 && digits.starts_with("86") {
                    &digits[2..]
                } else {
                    digits.as_str()
                };
                if local.len() == 11 {
                    return format!("{}****{}", &local[..3], &local[7..]);
                }
                return raw.to_string();
            }
            if let Some(email) = c.email.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return email.to_string();
            }
        }
        "WorkBuddy".into()
    }

    fn login_profile(accounts: &Value, uid: &str) -> (Option<String>, Option<String>) {
        let data = accounts.get("data").unwrap_or(accounts);
        let Some(list) = data
            .get("allAccounts")
            .or_else(|| data.get("accounts"))
            .and_then(Value::as_array)
        else {
            return (None, None);
        };
        let matched = list
            .iter()
            .find(|a| !uid.is_empty() && a.get("uid").and_then(Value::as_str) == Some(uid))
            .or_else(|| {
                list.iter()
                    .find(|a| a.get("lastLogin").and_then(Value::as_bool) == Some(true))
            })
            .or_else(|| list.first());
        let Some(acc) = matched else {
            return (None, None);
        };
        let name = acc
            .get("nickname")
            .or_else(|| acc.get("nickName"))
            .or_else(|| acc.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string);
        let enterprise_id = acc
            .get("enterpriseId")
            .or_else(|| acc.get("enterprise_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string);
        (name, enterprise_id)
    }

    /// Turn a successful web sign-in into a pool account. Existing accounts are
    /// updated in place (same UID) so a re-login revives an invalidated entry
    /// instead of creating a duplicate.
    pub async fn login_account(
        &self,
        access_token: String,
        refresh_token: Option<String>,
        expires_in: Option<i64>,
        refresh_expires_in: Option<i64>,
        enterprise_id: Option<String>,
    ) -> Result<Account, ApiError> {
        let token = access_token
            .trim()
            .trim_start_matches("Bearer ")
            .trim()
            .to_string();
        if token.is_empty() {
            return Err(ApiError::bad_request(
                "login did not return an access token",
            ));
        }
        let claims = decode_jwt_claims(&token);
        let uid = claims
            .as_ref()
            .and_then(|c| c.sub.clone())
            .unwrap_or_default();
        let mut name = Self::login_display_name(claims.as_ref());
        let mut enterprise = enterprise_id.filter(|s| !s.trim().is_empty());
        if let Ok(accounts) = self.http.fetch_login_accounts(&token).await {
            let (profile_name, profile_enterprise) = Self::login_profile(&accounts, &uid);
            if let Some(v) = profile_name {
                name = v;
            }
            if enterprise.is_none() {
                enterprise = profile_enterprise;
            }
        }
        if uid.is_empty() {
            return Err(ApiError::bad_request(
                "could not resolve account UID from the login token",
            ));
        }
        let now = now_ms();
        let expires_at = expires_in
            .map(|s| now + s.saturating_mul(1000))
            .or_else(|| claims.as_ref().and_then(|c| c.exp).map(normalize_epoch_ms));
        let refresh_expires_at = refresh_expires_in.map(|s| now + s.saturating_mul(1000));
        let mut acc = Account::new(name, token);
        acc.uid = uid;
        acc.refresh_token = refresh_token.filter(|s| !s.trim().is_empty());
        acc.expires_at = expires_at;
        acc.refresh_expires_at = refresh_expires_at;
        acc.enterprise_id = enterprise;
        let mut store = self.store.write().await;
        if let Some(existing) = store
            .accounts
            .iter_mut()
            .find(|a| !a.uid.is_empty() && a.uid == acc.uid)
        {
            existing.access_token = acc.access_token;
            if acc.refresh_token.is_some() {
                existing.refresh_token = acc.refresh_token;
            }
            existing.expires_at = acc.expires_at.or(existing.expires_at);
            existing.refresh_expires_at = acc.refresh_expires_at.or(existing.refresh_expires_at);
            if acc.enterprise_id.is_some() {
                existing.enterprise_id = acc.enterprise_id;
            }
            existing.invalid = false;
            existing.cooldown_until = None;
            existing.last_error = None;
            let out = existing.clone();
            drop(store);
            self.save_now().await;
            Ok(out)
        } else {
            store.accounts.push(acc.clone());
            drop(store);
            self.save_now().await;
            Ok(acc)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_account(
        &self,
        id: &str,
        name: Option<String>,
        enabled: Option<bool>,
        weight: Option<u32>,
        endpoint: Option<Option<String>>,
        access_token: Option<String>,
        refresh_token: Option<String>,
        enterprise_id: Option<String>,
        domain: Option<String>,
        is_oversea: Option<bool>,
    ) -> Option<Account> {
        let mut store = self.store.write().await;
        let acc = store
            .accounts
            .iter_mut()
            .find(|a| a.id == id || a.uid == id)?;
        if let Some(v) = name {
            acc.name = v;
        }
        if let Some(v) = enabled {
            acc.enabled = v;
            if v {
                acc.invalid = false;
                acc.cooldown_until = None;
            }
        }
        if let Some(v) = weight {
            acc.weight = v.max(1);
        }
        if let Some(v) = endpoint {
            acc.endpoint = v.filter(|s| !s.trim().is_empty());
        }
        if let Some(raw) = access_token {
            let token = raw.trim().trim_start_matches("Bearer ").trim().to_string();
            if !token.is_empty() {
                let claims = decode_jwt_claims(&token);
                acc.access_token = token;
                if let Some(exp) = claims.as_ref().and_then(|c| c.exp) {
                    acc.expires_at = Some(normalize_epoch_ms(exp));
                }
                if acc.uid.is_empty() {
                    acc.uid = claims
                        .as_ref()
                        .and_then(|c| c.sub.clone())
                        .unwrap_or_default();
                }
                acc.invalid = false;
                acc.cooldown_until = None;
                acc.last_error = None;
            }
        }
        if let Some(raw) = refresh_token {
            let token = raw.trim().to_string();
            if !token.is_empty() {
                acc.refresh_token = Some(token);
            }
        }
        if let Some(eid) = enterprise_id {
            let trimmed = eid.trim();
            acc.enterprise_id = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(domain) = domain {
            let trimmed = domain.trim();
            acc.domain = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(v) = is_oversea {
            acc.is_oversea = v;
        }
        let out = acc.clone();
        drop(store);
        self.save_now().await;
        Some(out)
    }

    pub async fn refresh_account(&self, id: &str, force: bool) -> Result<Account, ApiError> {
        let _guard = self.refresh_lock.lock().await;
        let acc = self.account(id).await.ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, "not_found", "account not found")
        })?;
        let Some(rt) = acc.refresh_token.clone() else {
            return Err(ApiError::bad_request("account has no refresh token"));
        };
        if !force {
            if let Some(exp) = acc.expires_at {
                if exp - now_ms() > 60_000 {
                    return Ok(acc);
                }
            }
        }
        let endpoint = acc.effective_endpoint(&self.config.upstream.endpoint);
        let result = self.http.refresh(endpoint, &rt).await;
        match result {
            Ok(r) => {
                let claims = decode_jwt_claims(&r.access_token);
                let expires_at = r
                    .expires_in
                    .map(|s| now_ms() + s * 1000)
                    .or_else(|| claims.as_ref().and_then(|c| c.exp).map(normalize_epoch_ms));
                let refresh_expires_at = r.refresh_expires_in.map(|s| now_ms() + s * 1000);
                let mut store = self.store.write().await;
                // Match on the stable id only. Manually imported accounts can
                // have an empty `uid`, and `uid` equality would then write the
                // refreshed token to an unrelated account; the error branch
                // below already uses `id` alone.
                let Some(a) = store.accounts.iter_mut().find(|a| a.id == acc.id) else {
                    return Err(ApiError::new(
                        StatusCode::NOT_FOUND,
                        "not_found",
                        "account disappeared",
                    ));
                };
                a.access_token = r.access_token;
                if let Some(rt) = r.refresh_token {
                    a.refresh_token = Some(rt);
                }
                a.expires_at = expires_at;
                a.refresh_expires_at = refresh_expires_at;
                a.last_refresh_at = Some(now_ms());
                a.last_error = None;
                a.invalid = false;
                a.cooldown_until = None;
                let out = a.clone();
                drop(store);
                self.save_now().await;
                tracing::info!(account = %out.name, "token refreshed");
                Ok(out)
            }
            Err(e) => {
                let msg = format!("{e:#}");
                let invalid = msg.contains("HTTP 401") || msg.contains("HTTP 403");
                let mut store = self.store.write().await;
                if let Some(a) = store.accounts.iter_mut().find(|a| a.id == acc.id) {
                    a.last_error = Some(crate::upstream::truncate(&msg, 300));
                    if invalid {
                        a.invalid = true;
                    }
                }
                drop(store);
                self.save_now().await;
                Err(ApiError::upstream(
                    StatusCode::UNAUTHORIZED,
                    format!("token refresh failed: {msg}"),
                    None,
                ))
            }
        }
    }

    async fn ensure_token(&self, acc: &Account) -> Result<Account, ApiError> {
        let s = self.settings().await;
        let soon = acc
            .expires_at
            .map(|exp| exp - now_ms() <= s.refresh_before_secs * 1000)
            .unwrap_or(false);
        if soon && acc.refresh_token.is_some() {
            return self.refresh_account(&acc.id, true).await;
        }
        if acc.expires_at.map(|exp| exp <= now_ms()).unwrap_or(false) && acc.refresh_token.is_none()
        {
            return Err(ApiError::upstream(
                StatusCode::UNAUTHORIZED,
                "access token expired and no refresh token is available",
                None,
            ));
        }
        Ok(acc.clone())
    }

    async fn mark_failure(&self, acc: &Account, status: StatusCode, message: &str) {
        let s = self.settings().await;
        let now = now_ms();
        let cooldown = if status == StatusCode::TOO_MANY_REQUESTS {
            s.cooldown_secs
        } else {
            s.failure_cooldown_secs
        };
        let mut store = self.store.write().await;
        if let Some(a) = store.accounts.iter_mut().find(|a| a.id == acc.id) {
            a.last_error = Some(crate::upstream::truncate(message, 400));
            a.cooldown_until = Some(now + cooldown as i64 * 1000);
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                a.invalid = true;
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    async fn mark_success(&self, acc: &Account, latency_ms: u64, usage: Option<&Value>) {
        let mut store = self.store.write().await;
        if let Some(a) = store.accounts.iter_mut().find(|a| a.id == acc.id) {
            a.last_used_at = Some(now_ms());
            a.last_error = None;
            let _ = (latency_ms, usage);
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub async fn record_request(&self, rec: RequestRecord) {
        let mut store = self.store.write().await;
        store.record(rec);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub async fn select_accounts(&self, exclude: &HashSet<String>) -> Vec<Account> {
        let store = self.store.read().await;
        let s = &store.settings;
        let now = now_ms();
        let mut list: Vec<Account> = store
            .accounts
            .iter()
            .filter(|a| !exclude.contains(&a.id))
            .filter(|a| a.is_available(now))
            .filter(|a| {
                !(a.expires_at.map(|e| e <= now).unwrap_or(false) && a.refresh_token.is_none())
            })
            .cloned()
            .collect();
        if list.is_empty() {
            return list;
        }
        match s.rotation_strategy.as_str() {
            "least_recent" | "least-recent" => {
                list.sort_by_key(|a| (a.last_used_at.unwrap_or(0), a.stats.requests));
            }
            "weighted" => {
                let mut out = Vec::with_capacity(list.len());
                let mut pool = list;
                while !pool.is_empty() {
                    let total: u64 = pool.iter().map(|a| a.weight.max(1) as u64).sum();
                    let mut pick = rand::random_range(0..total);
                    let mut idx = 0;
                    for (i, a) in pool.iter().enumerate() {
                        let w = a.weight.max(1) as u64;
                        if pick < w {
                            idx = i;
                            break;
                        }
                        pick -= w;
                    }
                    out.push(pool.remove(idx));
                }
                list = out;
            }
            _ => {
                let start = self.rr.fetch_add(1, Ordering::Relaxed) % list.len();
                list.rotate_left(start);
            }
        }
        list.truncate(s.max_retries.max(1));
        list
    }

    /// Resolve the account and endpoint for an interactive WorkBuddy helper
    /// call (queue status/cancel, busy levels, prediction, decisions, config).
    ///
    /// Unlike chat rotation this picks a single available account and does not
    /// cool it down on failure: these calls are advisory and a failure must
    /// never evict a healthy account from the pool.
    pub async fn helper_account(&self) -> Result<(Account, String), ApiError> {
        let accounts = self.select_accounts(&HashSet::new()).await;
        let Some(acc) = accounts.into_iter().next() else {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "no_available_account",
                "no WorkBuddy account is currently available; add one in the admin UI",
            ));
        };
        let acc = self.ensure_token(&acc).await?;
        let endpoint = acc
            .effective_endpoint(&self.config.upstream.endpoint)
            .to_string();
        Ok((acc, endpoint))
    }

    /// Middleware for the new satellite endpoints: retry once with a fresh
    /// token on 401, since the helper path must not cool accounts down.
    async fn with_helper_account<T, F, Fut>(&self, mut call: F) -> Result<T, ApiError>
    where
        F: FnMut(Account, String) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<T>>,
    {
        let (acc, endpoint) = self.helper_account().await?;
        match call(acc.clone(), endpoint.clone()).await {
            Ok(v) => Ok(v),
            Err(first) => {
                // Only a rejected token is worth refreshing and retrying; a
                // queue/network error would just repeat the same call.
                let first_text = format!("{first:#}");
                let unauthorized = first_text.contains("401") || first_text.contains("403");
                if !unauthorized || acc.refresh_token.is_none() {
                    return Err(ApiError::upstream(
                        StatusCode::BAD_GATEWAY,
                        first_text,
                        None,
                    ));
                }
                let fresh = match self.refresh_account(&acc.id, true).await {
                    Ok(fresh) => fresh,
                    Err(e) => {
                        return Err(ApiError::upstream(
                            StatusCode::UNAUTHORIZED,
                            format!("{first_text}; token refresh failed: {}", e.message),
                            None,
                        ))
                    }
                };
                let endpoint = fresh
                    .effective_endpoint(&self.config.upstream.endpoint)
                    .to_string();
                call(fresh, endpoint).await.map_err(|e| {
                    ApiError::upstream(
                        StatusCode::BAD_GATEWAY,
                        format!("{first_text}; retry failed: {e:#}"),
                        None,
                    )
                })
            }
        }
    }

    pub async fn queue_status(
        &self,
        model: &str,
        conversation: &ConversationIds,
    ) -> Result<Value, ApiError> {
        let domain = self.login_domain();
        let conversation = conversation.clone();
        self.with_helper_account(|acc, endpoint| {
            let model = model.to_string();
            let domain = domain.clone();
            let conversation = conversation.clone();
            async move {
                self.http
                    .queue_status(
                        &endpoint,
                        &acc.access_token,
                        &acc.uid,
                        acc.enterprise_id.as_deref(),
                        Some(&domain),
                        &model,
                        &conversation,
                    )
                    .await
            }
        })
        .await
    }

    pub async fn queue_cancel(
        &self,
        model: &str,
        conversation: &ConversationIds,
    ) -> Result<Value, ApiError> {
        let domain = self.login_domain();
        let conversation = conversation.clone();
        self.with_helper_account(|acc, endpoint| {
            let model = model.to_string();
            let domain = domain.clone();
            let conversation = conversation.clone();
            async move {
                self.http
                    .queue_cancel(
                        &endpoint,
                        &acc.access_token,
                        &acc.uid,
                        acc.enterprise_id.as_deref(),
                        Some(&domain),
                        &model,
                        &conversation,
                    )
                    .await
            }
        })
        .await
    }

    pub async fn model_busy(&self, models: &[String]) -> Result<Value, ApiError> {
        self.with_helper_account(|acc, endpoint| {
            let models = models.to_vec();
            async move {
                self.http
                    .chat_busy(&endpoint, &acc.access_token, &acc.uid, &models)
                    .await
            }
        })
        .await
    }

    pub async fn credit_prediction(
        &self,
        body: &Value,
        conversation: &ConversationIds,
    ) -> Result<Value, ApiError> {
        let domain = self.login_domain();
        let conversation = conversation.clone();
        self.with_helper_account(|acc, endpoint| {
            let body = body.clone();
            let domain = domain.clone();
            let conversation = conversation.clone();
            async move {
                self.http
                    .chat_prediction(
                        &endpoint,
                        &acc.access_token,
                        &acc.uid,
                        acc.enterprise_id.as_deref(),
                        Some(&domain),
                        &body,
                        &conversation,
                    )
                    .await
            }
        })
        .await
    }

    pub async fn chat_decisions(
        &self,
        body: &Value,
        conversation: &ConversationIds,
    ) -> Result<Value, ApiError> {
        let domain = self.login_domain();
        let conversation = conversation.clone();
        self.with_helper_account(|acc, endpoint| {
            let body = body.clone();
            let domain = domain.clone();
            let conversation = conversation.clone();
            async move {
                self.http
                    .chat_decisions(
                        &endpoint,
                        &acc.access_token,
                        &acc.uid,
                        acc.enterprise_id.as_deref(),
                        Some(&domain),
                        &body,
                        &conversation,
                    )
                    .await
            }
        })
        .await
    }

    pub async fn feature_flag(
        &self,
        ename: &str,
        custom_value: Option<&str>,
    ) -> Result<bool, ApiError> {
        let ename = ename.to_string();
        let custom = custom_value.map(ToString::to_string);
        self.with_helper_account(|acc, endpoint| {
            let ename = ename.clone();
            let custom = custom.clone();
            async move {
                self.http
                    .feature_flag_check(
                        &endpoint,
                        &acc.access_token,
                        &acc.uid,
                        &ename,
                        custom.as_deref(),
                    )
                    .await
            }
        })
        .await
    }

    /// The cached `/v3/config` document plus the merged model catalogue.
    pub async fn product_config(&self) -> Result<Value, ApiError> {
        let cached = self.models.read().await.remote_config.clone();
        if let Some(config) = cached {
            let models = self.models.read().await.models.clone();
            return Ok(json!({"config": config, "models": models}));
        }
        self.refresh_models().await?;
        let cache = self.models.read().await;
        let config = cache.remote_config.clone().unwrap_or(Value::Null);
        let models = cache.models.clone();
        Ok(json!({"config": config, "models": models}))
    }

    // ------------------------------------------------------------------ chat

    pub async fn chat_with_rotation(
        &self,
        body: &Value,
        model: &str,
        conversation: &ConversationIds,
    ) -> Result<(Account, Response), ApiError> {
        let attempts = self.select_accounts(&HashSet::new()).await;
        if attempts.is_empty() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "no_available_account",
                "no WorkBuddy account is currently available; add one in the admin UI",
            ));
        }
        let mut last_error = String::from("all accounts failed");
        for acc in attempts {
            let acc = match self.ensure_token(&acc).await {
                Ok(a) => a,
                Err(e) => {
                    tracing::warn!(account = %acc.name, "token unavailable: {}", e.message);
                    last_error = e.message;
                    continue;
                }
            };
            let endpoint = acc
                .effective_endpoint(&self.config.upstream.endpoint)
                .to_string();
            let started = std::time::Instant::now();
            let default_domain = self.login_domain();
            let domain = acc.effective_domain(&default_domain).to_string();
            let resp = match self
                .http
                .chat(
                    &endpoint,
                    &acc.access_token,
                    &acc.uid,
                    acc.enterprise_id.as_deref(),
                    Some(&domain),
                    model,
                    body,
                    conversation,
                )
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    let msg = format!("{e:#}");
                    tracing::warn!(account = %acc.name, "upstream transport error: {msg}");
                    self.mark_failure(&acc, StatusCode::BAD_GATEWAY, &msg).await;
                    last_error = msg;
                    continue;
                }
            };
            let status = resp.status();
            if status.is_success() {
                // The gateway may answer a capacity-queue rejection with HTTP
                // 200 and a JSON body instead of an SSE stream. Detect that
                // before the adapter treats it as a protocol error.
                let is_sse = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains("text/event-stream"));
                if !is_sse {
                    let content_type = resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(ToString::to_string);
                    let body_bytes = resp.bytes().await.unwrap_or_default();
                    if let Ok(v) = serde_json::from_slice::<Value>(&body_bytes) {
                        if let Some(queue) = parse_queue_error(&v) {
                            let retry_after = queue.retry_after.or(Some(5));
                            let mut err = queue.into_api_error();
                            if let Some(extra) = err.extra.as_mut() {
                                extra.retry_after = retry_after;
                            }
                            return Err(err);
                        }
                    }
                    let mut rebuilt = http::Response::new(body_bytes);
                    *rebuilt.status_mut() = status;
                    if let Some(ct) = content_type {
                        if let Ok(value) = http::HeaderValue::from_str(&ct) {
                            rebuilt.headers_mut().insert("content-type", value);
                        }
                    }
                    let rebuilt: reqwest::Response = rebuilt.into();
                    let latency = started.elapsed().as_millis() as u64;
                    self.mark_success(&acc, latency, None).await;
                    return Ok((acc, rebuilt));
                }
                let latency = started.elapsed().as_millis() as u64;
                self.mark_success(&acc, latency, None).await;
                return Ok((acc, resp));
            }

            let text = resp.text().await.unwrap_or_default();
            // 6020/6021/6022 are capacity-queue states, not account failures:
            // rotating to another account would scatter the queued request.
            // Surface them as a retryable 429 instead of cooling the account.
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(queue) = parse_queue_error(&v) {
                    let retry_after = queue.retry_after.or(Some(5));
                    let mut err = queue.into_api_error();
                    if let Some(extra) = err.extra.as_mut() {
                        extra.retry_after = retry_after;
                    }
                    return Err(err);
                }
            }
            let (msg, code) = parse_upstream_error(status, &text);
            last_error = msg.clone();
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                // A 401 can be caused by a token rotated elsewhere; try once.
                match self.refresh_account(&acc.id, true).await {
                    Ok(fresh) => {
                        let endpoint = fresh
                            .effective_endpoint(&self.config.upstream.endpoint)
                            .to_string();
                        let fresh_default = self.login_domain();
                        let fresh_domain = fresh.effective_domain(&fresh_default).to_string();
                        if let Ok(r) = self
                            .http
                            .chat(
                                &endpoint,
                                &fresh.access_token,
                                &fresh.uid,
                                fresh.enterprise_id.as_deref(),
                                Some(&fresh_domain),
                                model,
                                body,
                                conversation,
                            )
                            .await
                        {
                            if r.status().is_success() {
                                self.mark_success(
                                    &fresh,
                                    started.elapsed().as_millis() as u64,
                                    None,
                                )
                                .await;
                                return Ok((fresh, r));
                            }
                            let st = r.status();
                            let t = r.text().await.unwrap_or_default();
                            let (m, _) = parse_upstream_error(st, &t);
                            last_error = m;
                        }
                    }
                    Err(e) => {
                        last_error = e.message;
                    }
                }
                self.mark_failure(&acc, StatusCode::UNAUTHORIZED, &last_error)
                    .await;
                continue;
            }
            if is_retryable(status) {
                self.mark_failure(&acc, status, &msg).await;
                continue;
            }
            return Err(ApiError {
                status,
                message: msg,
                kind: "upstream_error".into(),
                code,
                request_id: None,
                extra: None,
            });
        }
        Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "all_accounts_failed",
            last_error,
        ))
    }

    // ----------------------------------------------------------------- models

    pub async fn refresh_models(&self) -> Result<Vec<Value>, ApiError> {
        let accounts = self.accounts().await;
        let candidates: Vec<Account> = accounts
            .into_iter()
            .filter(|a| a.is_available(now_ms()))
            .collect();
        if candidates.is_empty() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "no_available_account",
                "no account available to fetch models",
            ));
        }
        let mut last_error = String::from("no account could fetch models");
        for acc in candidates {
            let acc = match self.ensure_token(&acc).await {
                Ok(acc) => acc,
                Err(e) => {
                    last_error = e.message;
                    continue;
                }
            };
            let endpoint = acc
                .effective_endpoint(&self.config.upstream.endpoint)
                .to_string();
            let fetched = self
                .http
                .fetch_models(&endpoint, &acc.access_token, &acc.uid)
                .await;
            match fetched {
                Ok(v) => {
                    let models = v
                        .get("data")
                        .and_then(|d| d.get("models"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if models.is_empty() {
                        last_error = "upstream returned an empty model catalogue".into();
                        continue;
                    }
                    // `/v2/enterprises/personal/models` lacks the rich metadata
                    // (reasoning block, contextWindow, tags) the desktop gets
                    // from `/v3/config`; merge it by model id when available.
                    let remote = self
                        .http
                        .product_config(&endpoint, &acc.access_token, &acc.uid, &[])
                        .await
                        .ok()
                        .and_then(|resp| resp.get("data").filter(|d| d.is_object()).cloned());
                    let merged = match &remote {
                        Some(config) => merge_product_models(models, config),
                        None => models,
                    };
                    let mut cache = self.models.write().await;
                    cache.fetched_at = now_ms();
                    cache.models = merged.clone();
                    cache.error = None;
                    if remote.is_some() {
                        cache.remote_config = remote;
                    }
                    return Ok(merged);
                }
                Err(e) => {
                    last_error = format!("{e:#}");
                }
            }
        }
        let mut cache = self.models.write().await;
        cache.error = Some(last_error.clone());
        Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "models_error",
            last_error,
        ))
    }

    pub async fn models(&self) -> (Vec<Value>, Option<String>) {
        let cache = self.models.read().await.clone();
        if !cache.models.is_empty() {
            return (cache.models, cache.error);
        }
        (fallback_models(), cache.error)
    }

    /// Whether the catalogue marks this model as reasoning-capable.
    ///
    /// `reasoning_summary: auto` is only attached to requests whose model can
    /// reason (or whose caller explicitly picked an effort), mirroring the
    /// official client's `enableThinking` gate.
    pub async fn model_supports_reasoning(&self, model: &str) -> bool {
        let (models, _) = self.models().await;
        models
            .iter()
            .find(|m| m.get("id").and_then(Value::as_str) == Some(model))
            .map(|m| {
                m.get("supportsReasoning")
                    .and_then(Value::as_bool)
                    .or_else(|| {
                        m.get("reasoning")
                            .and_then(|r| r.get("effort"))
                            .and_then(Value::as_str)
                            .map(|e| !e.is_empty() && e != "none")
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    /// Whether the catalogue marks this model as accepting image parts.
    ///
    /// Unknown models stay optimistic (return `true`) so a temporary catalogue
    /// miss never strips screenshots from a capable model. An explicit
    /// `supportsImages: false` is the only signal that triggers text fallback.
    pub async fn model_supports_images(&self, model: &str) -> bool {
        let (models, _) = self.models().await;
        crate::api::responses::model_supports_images_from_catalogue(&models, model)
    }

    // ------------------------------------------------------------- local auth

    pub async fn local_auth_path(&self) -> Option<PathBuf> {
        let s = self.settings().await.local_auth_path;
        let path = expand_tilde(&s);
        if path.exists() {
            Some(path)
        } else {
            None
        }
    }

    pub fn read_local_auth(path: &Path) -> Result<LocalAuth> {
        let raw =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let v: Value =
            serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
        let account = v.get("account").cloned().unwrap_or(Value::Null);
        let auth = v.get("auth").cloned().unwrap_or(Value::Null);
        let access = auth
            .get("accessToken")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("no auth.accessToken in {}", path.display()))?;
        let uid = account
            .get("uid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let name = account
            .get("nickname")
            .and_then(Value::as_str)
            .or_else(|| account.get("phoneNumber").and_then(Value::as_str))
            .unwrap_or("WorkBuddy")
            .to_string();
        let refresh = auth
            .get("refreshToken")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let domain = auth
            .get("domain")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let expires_at = auth
            .get("expiresAt")
            .and_then(Value::as_i64)
            .map(normalize_epoch_ms)
            .or_else(|| jwt_expires_at_ms(access));
        let refresh_expires_at = auth
            .get("refreshExpiresAt")
            .and_then(Value::as_i64)
            .map(normalize_epoch_ms);
        Ok(LocalAuth {
            uid,
            name,
            access_token: access.to_string(),
            refresh_token: refresh,
            expires_at,
            refresh_expires_at,
            domain,
        })
    }

    /// Desktop WorkBuddy keeps a copy of each session in the auth directory
    /// (`workbuddy-desktop.<timestamp>...info`) when switching accounts, while
    /// `workbuddy-desktop.info` only tracks the most recent login. Scanning the
    /// directory lets the proxy pick up rotations for accounts that are no
    /// longer the active desktop session.
    fn read_local_auth_candidates(path: &Path) -> Vec<LocalAuth> {
        let mut out = Vec::new();
        if let Ok(local) = Self::read_local_auth(path) {
            out.push(local);
        }
        if let Some(dir) = path.parent() {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p == path || p.extension().and_then(|s| s.to_str()) != Some("info") {
                        continue;
                    }
                    if let Ok(local) = Self::read_local_auth(&p) {
                        out.push(local);
                    }
                }
            }
        }
        out
    }

    pub async fn import_local_auth(&self) -> Result<Account, ApiError> {
        let configured_path = self.settings().await.local_auth_path;
        let path = self.local_auth_path().await.ok_or_else(|| {
            ApiError::bad_request(format!(
                "local WorkBuddy auth file not found: {configured_path}"
            ))
        })?;
        let local = Self::read_local_auth(&path)
            .map_err(|e| ApiError::bad_request(format!("failed to read local auth: {e:#}")))?;
        let mut store = self.store.write().await;
        if let Some(a) = store.accounts.iter_mut().find(|a| a.uid == local.uid) {
            a.access_token = local.access_token;
            a.refresh_token = local.refresh_token;
            a.expires_at = local.expires_at;
            a.refresh_expires_at = local.refresh_expires_at;
            if local.domain.is_some() {
                a.domain = local.domain;
            }
            a.invalid = false;
            a.cooldown_until = None;
            a.last_error = None;
            let out = a.clone();
            drop(store);
            self.save_now().await;
            return Ok(out);
        }
        let mut acc = Account::new(local.name, local.access_token);
        acc.uid = local.uid;
        acc.refresh_token = local.refresh_token;
        acc.expires_at = local.expires_at.or(acc.expires_at);
        acc.refresh_expires_at = local.refresh_expires_at;
        acc.domain = local.domain;
        store.accounts.push(acc.clone());
        drop(store);
        self.save_now().await;
        Ok(acc)
    }

    /// Pull fresh tokens written by the desktop app, including archived session
    /// files, but never overwrite a token that is newer than the one on disk.
    pub async fn sync_local_auth(&self) {
        let Some(path) = self.local_auth_path().await else {
            return;
        };
        let candidates = Self::read_local_auth_candidates(&path);
        if candidates.is_empty() {
            return;
        }
        let mut freshest: HashMap<String, (i64, LocalAuth)> = HashMap::new();
        for local in candidates {
            if local.uid.is_empty() {
                continue;
            }
            let freshness = auth_freshness(
                local.expires_at,
                local.refresh_token.as_deref(),
                local.refresh_expires_at,
            );
            let slot = freshest
                .entry(local.uid.clone())
                .or_insert((freshness, local.clone()));
            if freshness > slot.0 {
                *slot = (freshness, local);
            }
        }
        let mut store = self.store.write().await;
        let mut changed = false;
        for a in store.accounts.iter_mut() {
            let Some((local_freshness, local)) = freshest.get(&a.uid) else {
                continue;
            };
            let cur_freshness = auth_freshness(
                a.expires_at,
                a.refresh_token.as_deref(),
                a.refresh_expires_at,
            );
            if *local_freshness <= cur_freshness + 1000 {
                continue;
            }
            let recovered = a.invalid;
            a.access_token = local.access_token.clone();
            if local.refresh_token.is_some() {
                a.refresh_token = local.refresh_token.clone();
            }
            if local.domain.is_some() {
                a.domain = local.domain.clone();
            }
            a.expires_at = local.expires_at;
            a.refresh_expires_at = local.refresh_expires_at;
            a.invalid = false;
            a.cooldown_until = None;
            a.last_error = None;
            changed = true;
            if recovered {
                tracing::info!(account = %a.name, "recovered invalid account from newer local WorkBuddy auth file");
            } else {
                tracing::info!(account = %a.name, "synced rotated token from local WorkBuddy auth file");
            }
        }
        drop(store);
        if changed {
            self.save_now().await;
        }
    }

    // ------------------------------------------------------------------- keys

    pub async fn create_key(&self, name: String) -> ApiKey {
        let key = ApiKey {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            key: format!("sk-wb-{}", uuid::Uuid::new_v4().simple()),
            enabled: true,
            created_at: now_ms(),
            last_used_at: None,
            request_count: 0,
        };
        self.store.write().await.api_keys.push(key.clone());
        self.save_now().await;
        key
    }

    pub async fn delete_key(&self, id: &str) -> bool {
        let mut store = self.store.write().await;
        let before = store.api_keys.len();
        store.api_keys.retain(|k| k.id != id);
        let removed = store.api_keys.len() != before;
        drop(store);
        if removed {
            self.save_now().await;
        }
        removed
    }

    pub async fn validate_api_key(&self, key: &str) -> bool {
        let mut store = self.store.write().await;
        if let Some(k) = store.find_key(key) {
            k.last_used_at = Some(now_ms());
            k.request_count += 1;
            drop(store);
            self.dirty.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    pub async fn update_settings(&self, new: Settings) {
        let mut store = self.store.write().await;
        store.settings = new;
        drop(store);
        self.save_now().await;
    }

    pub async fn overview(&self) -> Value {
        let store = self.store.read().await;
        let now = now_ms();
        let accounts: Vec<Value> = store
            .accounts
            .iter()
            .map(|a| {
                json!({
                    "id": a.id,
                    "name": a.name,
                    "uid": a.uid,
                    "status": a.public_status(now),
                    "enabled": a.enabled,
                    "expires_at": a.expires_at,
                    "last_used_at": a.last_used_at,
                    "last_error": a.last_error,
                    "stats": a.stats,
                })
            })
            .collect();
        json!({
            "started_at": self.started_at,
            "now": now,
            "totals": store.totals,
            "accounts": accounts,
            "recent": store.recent,
            "settings": store.settings,
            "upstream": {
                "endpoint": self.config.upstream.endpoint,
            },
            "models_cached": self.models.read().await.models.len(),
        })
    }
}

// --------------------------------------------------------------- #1 check-in

/// Local calendar date `YYYY-MM-DD` used only for throttling/logging; the
/// authoritative "did I check in today" answer is the upstream's
/// `today_checked_in` flag.
pub fn local_date(now_ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(now_ms)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".into())
}

/// Whether the background scheduler may query/claim for this account now.
pub fn checkin_due(acc: &Account, settings: &Settings, now: i64) -> bool {
    if !settings.checkin_enabled
        || !acc.enabled
        || acc.invalid
        || acc.cooldown_until.unwrap_or(0) > now
    {
        return false;
    }
    if acc.checkin_skip_reason.is_some() {
        return false;
    }
    if let Some(last) = acc.checkin_last_at {
        let interval = settings.checkin_interval_secs.saturating_mul(1000) as i64;
        if now.saturating_sub(last) < interval {
            return false;
        }
    }
    let checked_today = acc.checkin_last_date.as_deref() == Some(local_date(now).as_str())
        && acc.checkin_checked_in == Some(true);
    !checked_today
}

impl AppState {
    fn checkin_endpoint(&self, acc: &Account, settings: &Settings) -> String {
        settings
            .checkin_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| acc.effective_endpoint(&self.config.upstream.endpoint))
            .to_string()
    }

    async fn update_account_fields(
        &self,
        id: &str,
        f: impl FnOnce(&mut Account),
    ) -> Option<Account> {
        let mut store = self.store.write().await;
        let acc = store
            .accounts
            .iter_mut()
            .find(|a| a.id == id || a.uid == id)?;
        f(acc);
        let out = acc.clone();
        drop(store);
        self.save_now().await;
        Some(out)
    }

    /// Query status and claim today's credits for one account.
    ///
    /// `force` is used by the manual admin trigger; the scheduler only calls
    /// accounts passing [`checkin_due`]. The upstream's `today_checked_in` is
    /// the only authority for idempotency; `1001` is treated as success too.
    pub async fn checkin_account(&self, id: &str, _force: bool) -> Result<Value, ApiError> {
        let acc = self.account(id).await.ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, "not_found", "account not found")
        })?;
        if !acc.enabled || acc.invalid {
            return Err(ApiError::bad_request("account is disabled or invalid"));
        }
        let settings = self.settings().await;
        let endpoint = self.checkin_endpoint(&acc, &settings);

        let status = match self
            .http
            .checkin_status(&endpoint, &acc.access_token, &acc.uid)
            .await
        {
            Ok(s) => s,
            Err(CheckinError::Unauthorized) => {
                let fresh = self.refresh_account(&acc.id, true).await?;
                let ep = self.checkin_endpoint(&fresh, &settings);
                match self
                    .http
                    .checkin_status(&ep, &fresh.access_token, &fresh.uid)
                    .await
                {
                    Ok(s) => s,
                    Err(e) => return self.record_checkin_error(&acc.id, e).await,
                }
            }
            Err(e) => return self.record_checkin_error(&acc.id, e).await,
        };

        let now = now_ms();
        if !status.active {
            self.update_account_fields(&acc.id, |a| {
                a.checkin_last_at = Some(now);
                a.checkin_last_date = Some(local_date(now));
                a.checkin_checked_in = Some(false);
                a.checkin_skip_reason = Some("inactive".into());
                a.checkin_last_error = None;
            })
            .await;
            return Ok(json!({"status": "inactive", "outcome": "inactive"}));
        }
        if status.today_checked_in {
            self.update_account_fields(&acc.id, |a| {
                a.checkin_last_at = Some(now);
                a.checkin_last_date = Some(local_date(now));
                a.checkin_checked_in = Some(true);
                a.checkin_last_streak = Some(status.streak_days);
                a.checkin_skip_reason = None;
                a.checkin_last_error = None;
            })
            .await;
            tracing::info!(account = %acc.name, streak_days = status.streak_days, "check-in already done today");
            return Ok(json!({
                "status": "already_checked_in",
                "outcome": "already_checked_in",
                "streak_days": status.streak_days,
            }));
        }

        let acc = self.account(&acc.id).await.unwrap_or(acc);
        let endpoint = self.checkin_endpoint(&acc, &settings);
        let claim = match self
            .http
            .checkin_claim(&endpoint, &acc.access_token, &acc.uid)
            .await
        {
            Ok(o) => o,
            Err(CheckinError::Unauthorized) => {
                let fresh = self.refresh_account(&acc.id, true).await?;
                let ep = self.checkin_endpoint(&fresh, &settings);
                match self
                    .http
                    .checkin_claim(&ep, &fresh.access_token, &fresh.uid)
                    .await
                {
                    Ok(o) => o,
                    Err(e) => return self.record_checkin_error(&acc.id, e).await,
                }
            }
            Err(e) => return self.record_checkin_error(&acc.id, e).await,
        };

        let now = now_ms();
        match claim {
            CheckinOutcome::Claimed {
                credit,
                streak_days,
                is_streak_day,
            } => {
                self.update_account_fields(&acc.id, |a| {
                    a.checkin_last_at = Some(now);
                    a.checkin_last_date = Some(local_date(now));
                    a.checkin_checked_in = Some(true);
                    a.checkin_last_credit = Some(credit);
                    a.checkin_last_streak = Some(streak_days);
                    a.checkin_skip_reason = None;
                    a.checkin_last_error = None;
                })
                .await;
                tracing::info!(
                    account = %acc.name,
                    credit,
                    streak_days,
                    is_streak_day,
                    "check-in done"
                );
                Ok(json!({
                    "status": "claimed",
                    "outcome": "claimed",
                    "credit": credit,
                    "streak_days": streak_days,
                    "is_streak_day": is_streak_day,
                }))
            }
            CheckinOutcome::AlreadyClaimed => {
                self.update_account_fields(&acc.id, |a| {
                    a.checkin_last_at = Some(now);
                    a.checkin_last_date = Some(local_date(now));
                    a.checkin_checked_in = Some(true);
                    a.checkin_last_streak = Some(status.streak_days);
                    a.checkin_skip_reason = None;
                    a.checkin_last_error = None;
                })
                .await;
                tracing::info!(account = %acc.name, "check-in already claimed upstream (1001)");
                Ok(json!({
                    "status": "already_claimed",
                    "outcome": "already_claimed",
                    "streak_days": status.streak_days,
                }))
            }
            CheckinOutcome::NotEligible(reason) => {
                self.update_account_fields(&acc.id, |a| {
                    a.checkin_last_at = Some(now);
                    a.checkin_last_date = Some(local_date(now));
                    a.checkin_skip_reason = Some("not_eligible".into());
                    a.checkin_last_error = None;
                })
                .await;
                tracing::info!(account = %acc.name, reason = %reason, "check-in skipped: not eligible");
                Ok(json!({
                    "status": "skipped",
                    "outcome": "not_eligible",
                    "reason": reason,
                }))
            }
            CheckinOutcome::Ended(reason) => {
                // The activity is over: stop all background attempts but leave
                // the user able to trigger a manual retry from the UI.
                self.update_account_fields(&acc.id, |a| {
                    a.checkin_last_at = Some(now);
                    a.checkin_last_date = Some(local_date(now));
                    a.checkin_skip_reason = Some("ended".into());
                    a.checkin_last_error = None;
                })
                .await;
                tracing::info!(account = %acc.name, reason = %reason, "check-in activity ended");
                Ok(json!({
                    "status": "skipped",
                    "outcome": "ended",
                    "reason": reason,
                }))
            }
            CheckinOutcome::Failed { code, msg } => {
                let message = format!("business error {code}: {msg}");
                self.update_account_fields(&acc.id, |a| {
                    a.checkin_last_at = Some(now);
                    a.checkin_last_date = Some(local_date(now));
                    a.checkin_last_error = Some(crate::upstream::truncate(&message, 300));
                })
                .await;
                tracing::warn!(account = %acc.name, %message, "check-in failed");
                Ok(json!({
                    "status": "error",
                    "outcome": "failed",
                    "code": code,
                    "error": message,
                }))
            }
        }
    }

    async fn record_checkin_error(&self, id: &str, err: CheckinError) -> Result<Value, ApiError> {
        let now = now_ms();
        let message = crate::upstream::truncate(&err.to_string(), 300);
        self.update_account_fields(id, |a| {
            a.checkin_last_at = Some(now);
            a.checkin_last_error = Some(message.clone());
        })
        .await;
        if matches!(err, CheckinError::Unauthorized) {
            return Err(ApiError::upstream(
                StatusCode::UNAUTHORIZED,
                format!("check-in unauthorized: {message}"),
                None,
            ));
        }
        Ok(json!({"status": "error", "outcome": "error", "error": message}))
    }

    // --------------------------------------------------------------- #2 credits

    async fn retry_source<T, F, Fut>(&self, mut f: F) -> Result<T, CheckinError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, CheckinError>>,
    {
        let mut attempt = 1;
        loop {
            match f().await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    let retryable = match &e {
                        CheckinError::Unauthorized => false,
                        CheckinError::Http(status, _) => {
                            *status == 0
                                || *status == 408
                                || *status == 429
                                || (500..600).contains(status)
                        }
                        CheckinError::Business(_, _) | CheckinError::Decode(_) => false,
                    };
                    if !retryable || attempt >= 3 {
                        return Err(e);
                    }
                    let base = (1000u64 << (attempt - 1)).min(8000);
                    let jitter = (rand::random_range(0..=60) as i64) - 30;
                    let wait = ((base as i64) * (100 + jitter) / 100).max(200) as u64;
                    tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                    attempt += 1;
                }
            }
        }
    }

    async fn refresh_personal_credits(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        is_oversea: bool,
        force: bool,
    ) -> Result<CreditsUsage, CheckinError> {
        let lang = if is_oversea { Some("en") } else { Some("zh") };
        // 1. summary (authoritative totals)
        let summary_resp = self
            .retry_source(|| self.http.resource_summary(endpoint, token, uid, lang))
            .await?;
        let summary = parse_summary(&summary_resp).map_err(CheckinError::Decode)?;

        let now = crate::store::now_ms();
        let day = chrono::Local::now().format("%Y-%m-%d").to_string();
        let slice_start = format!("{day} 00:00:00");
        let slice_end = format!("{day} 23:59:59");

        // Pure-free domestic users have no paid packages to list; skipping the
        // paid page is not an error.
        let pure_free = summary.subscription_package_code.is_none()
            && !summary.is_paid_user
            && !has_paid_package_in_summary(&summary_resp);
        let fetch_paid = !(pure_free && !is_oversea && !force);

        let mut resources: Vec<CreditResource> = Vec::new();
        let mut seen = HashSet::new();
        if fetch_paid {
            let paid = self
                .collect_packages(
                    endpoint,
                    token,
                    uid,
                    lang,
                    PackageKind::Paid,
                    &slice_start,
                    &slice_end,
                )
                .await?;
            for r in paid {
                if seen.insert(r.id.clone()) {
                    resources.push(r);
                }
            }
        }
        let free = self
            .collect_packages(
                endpoint,
                token,
                uid,
                lang,
                PackageKind::Free,
                &slice_start,
                &slice_end,
            )
            .await?;
        for r in free {
            if seen.insert(r.id.clone()) {
                resources.push(r);
            }
        }
        let _ = now;
        Ok(build_usage(Some(&summary), &resources, is_oversea, now))
    }

    #[allow(clippy::too_many_arguments)]
    async fn collect_packages(
        &self,
        endpoint: &str,
        token: &str,
        uid: &str,
        lang: Option<&str>,
        kind: PackageKind,
        slice_start: &str,
        slice_end: &str,
    ) -> Result<Vec<CreditResource>, CheckinError> {
        let mut out: Vec<CreditResource> = Vec::new();
        let mut seen = HashSet::new();
        let mut reported_total = 0u64;
        for page_number in 1..=10u32 {
            let mut page = PageReq {
                page_number,
                page_size: 200,
                slice_start: None,
                slice_end: None,
            };
            if kind == PackageKind::Free {
                page.slice_start = Some(slice_start.to_string());
                page.slice_end = Some(slice_end.to_string());
            }
            let (raw, total) = self
                .retry_source(|| {
                    self.http
                        .resource_packages_page(endpoint, token, uid, lang, kind, &page)
                })
                .await?;
            reported_total = if total > 0 { total } else { reported_total };
            let page_len = raw.len();
            for item in raw {
                if let Some(r) = crate::credits::parse_resource(&item) {
                    if seen.insert(r.id.clone()) {
                        out.push(r);
                    }
                }
            }
            if page_len < 200 || out.len() as u64 >= reported_total {
                break;
            }
        }
        if reported_total > out.len() as u64 {
            tracing::warn!(
                kind = ?kind,
                fetched = out.len(),
                total = reported_total,
                "resource pagination truncated; credit totals may be understated"
            );
        }
        Ok(out)
    }

    /// Refresh one account's credit snapshot. Read-only upstream calls.
    pub async fn refresh_credits(&self, id: &str, force: bool) -> Result<Account, ApiError> {
        let acc = self.account(id).await.ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, "not_found", "account not found")
        })?;
        if !acc.enabled || acc.invalid {
            return Err(ApiError::bad_request("account is disabled or invalid"));
        }
        let endpoint = acc
            .effective_endpoint(&self.config.upstream.endpoint)
            .to_string();

        let u = match self
            .fetch_credits_with_refresh(&acc, &endpoint, force)
            .await
        {
            Ok(u) => u,
            Err(e) => {
                let message = crate::upstream::truncate(&e.to_string(), 300);
                self.update_account_fields(&acc.id, |a| {
                    a.credits_error = Some(message.clone());
                })
                .await;
                if matches!(e, CheckinError::Unauthorized) {
                    return Err(ApiError::upstream(
                        StatusCode::UNAUTHORIZED,
                        format!("credit refresh unauthorized: {message}"),
                        None,
                    ));
                }
                return Err(ApiError::upstream(
                    StatusCode::BAD_GATEWAY,
                    format!("credit refresh failed: {message}"),
                    None,
                ));
            }
        };

        let now = now_ms();
        let snapshot = u.clone();
        let updated = self
            .update_account_fields(&acc.id, move |a| {
                a.credits_left = Some(snapshot.usage_left.clone());
                a.credits_total = Some(snapshot.usage_total.clone());
                a.credits_used = Some(snapshot.usage_used.clone());
                a.credits_edition = snapshot.edition_type.clone();
                a.credits_expire_at = snapshot.expire_at;
                a.credits_refresh_at = if snapshot.refresh_at.is_some() {
                    snapshot.refresh_at
                } else {
                    a.credits_refresh_at
                };
                a.credits_unlimited = snapshot.is_unlimited;
                a.credits_resources = Some(snapshot.resources.clone());
                a.credits_checked_at = Some(now);
                a.credits_error = None;
            })
            .await;
        tracing::info!(
            account = %acc.name,
            left = %u.usage_left,
            total = %u.usage_total,
            "credits refreshed"
        );
        updated
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found", "account disappeared"))
    }

    async fn fetch_credits_with_refresh(
        &self,
        acc: &Account,
        endpoint: &str,
        force: bool,
    ) -> Result<CreditsUsage, CheckinError> {
        match self.fetch_credits_once(acc, endpoint, force).await {
            Ok(u) => Ok(u),
            Err(CheckinError::Unauthorized) => {
                let fresh = self
                    .refresh_account(&acc.id, true)
                    .await
                    .map_err(|e| CheckinError::Http(e.status.as_u16(), e.message))?;
                let ep = fresh
                    .effective_endpoint(&self.config.upstream.endpoint)
                    .to_string();
                self.fetch_credits_once(&fresh, &ep, force).await
            }
            Err(e) => Err(e),
        }
    }

    async fn fetch_credits_once(
        &self,
        acc: &Account,
        endpoint: &str,
        force: bool,
    ) -> Result<CreditsUsage, CheckinError> {
        if let Some(eid) = acc
            .enterprise_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let resp = self
                .retry_source(|| {
                    self.http
                        .enterprise_usage(endpoint, &acc.access_token, &acc.uid, Some(eid))
                })
                .await?;
            let (left, total, unlimited, refresh) = parse_enterprise_usage(&resp)
                .ok_or_else(|| CheckinError::Decode("enterprise usage missing limitNum".into()))?;
            return Ok(CreditsUsage {
                usage_left: left,
                usage_total: total,
                usage_used: "0".into(),
                edition_type: None,
                subscription_package_name: None,
                expire_at: None,
                refresh_at: refresh,
                renew_flag: false,
                package_code: None,
                is_unlimited: unlimited,
                resources: Vec::new(),
            });
        }
        self.refresh_personal_credits(endpoint, &acc.access_token, &acc.uid, acc.is_oversea, force)
            .await
    }

    /// Credits due for the background scheduler.
    pub fn credits_due(acc: &Account, settings: &Settings, now: i64) -> bool {
        let interval = settings.credits_refresh_interval_secs;
        if interval == 0 || !acc.enabled || acc.invalid || acc.cooldown_until.unwrap_or(0) > now {
            return false;
        }
        match acc.credits_checked_at {
            None => true,
            Some(at) => now.saturating_sub(at) >= interval.saturating_mul(1000) as i64,
        }
    }

    /// Background entry point: refresh every due account, serially with a gap.
    pub async fn refresh_due_credits(&self) {
        let settings = self.settings().await;
        if settings.credits_refresh_interval_secs == 0 {
            return;
        }
        let now = now_ms();
        for acc in self.accounts().await {
            if !Self::credits_due(&acc, &settings, now) {
                continue;
            }
            if let Err(e) = self.refresh_credits(&acc.id, false).await {
                tracing::warn!(account = %acc.name, "credit refresh failed: {}", e.message);
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    /// Background entry point for check-ins.
    pub async fn checkin_due_accounts(&self) {
        let settings = self.settings().await;
        if !settings.checkin_enabled {
            return;
        }
        for acc in self.accounts().await {
            if !checkin_due(&acc, &settings, now_ms()) {
                continue;
            }
            if let Err(e) = self.checkin_account(&acc.id, false).await {
                tracing::warn!(account = %acc.name, "check-in failed: {}", e.message);
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
}

fn has_paid_package_in_summary(summary_resp: &Value) -> bool {
    summary_resp
        .get("data")
        .and_then(|d| d.get("Packages"))
        .and_then(Value::as_array)
        .is_some_and(|packages| {
            packages.iter().any(|p| {
                p.get("PackageCode")
                    .and_then(Value::as_str)
                    .is_some_and(|code| crate::credits::PAID_PACKAGE_CODES.contains(&code))
            })
        })
}

#[derive(Clone)]
pub struct LocalAuth {
    pub uid: String,
    pub name: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
    pub refresh_expires_at: Option<i64>,
    pub domain: Option<String>,
}

fn auth_freshness(
    expires_at: Option<i64>,
    refresh_token: Option<&str>,
    refresh_expires_at: Option<i64>,
) -> i64 {
    refresh_token
        .and_then(jwt_expires_at_ms)
        .or(refresh_expires_at)
        .or(expires_at)
        .unwrap_or(0)
}

pub fn fallback_models() -> Vec<Value> {
    // Snapshot of the upstream catalogue, used only until the first successful
    // `/v2/enterprises/personal/models` refresh.
    const MODELS: &[(&str, &str, i64, i64, bool, bool, bool)] = &[
        ("auto", "Auto", 256000, 32000, true, true, true),
        ("hy4free", "Hy4", 960000, 64000, true, true, true),
        ("hy4std", "Hy4", 960000, 64000, true, true, true),
        ("fast-model", "快速", 300000, 48000, true, true, true),
        ("balanced-model", "均衡", 300000, 48000, true, true, true),
        ("deep-model", "极致", 300000, 48000, true, true, true),
        ("hy3", "Hy3", 192000, 64000, true, true, true),
        ("hy3-x", "Hy3", 192000, 64000, true, true, true),
        (
            "hy4-preview-x",
            "Hy4 preview",
            960000,
            64000,
            true,
            true,
            true,
        ),
        ("default", "Default", 200000, 24000, true, true, false),
        ("glm-5.3", "GLM-5.3", 1000000, 64000, true, true, true),
        (
            "glm-5.3-flash",
            "GLM-5.3-Flash",
            1000000,
            131072,
            true,
            true,
            true,
        ),
        ("glm-5.2", "GLM-5.2", 1000000, 64000, true, true, true),
        ("glm-5.0", "GLM-5.0", 200000, 48000, true, true, false),
        ("glm-4.7", "GLM-4.7", 200000, 48000, true, true, false),
        ("glm-4.6", "GLM-4.6", 168000, 32000, true, true, false),
        ("glm-4.6v", "GLM-4.6V", 128000, 32000, true, true, true),
        (
            "minimax-m2.5",
            "MiniMax-M2.5",
            200000,
            48000,
            true,
            true,
            false,
        ),
        ("kimi-k3-1", "Kimi-K3", 1000000, 32000, true, true, true),
        (
            "kimi-k2.8-preview",
            "Kimi-K2.8-Preview",
            1000000,
            64000,
            true,
            true,
            true,
        ),
        ("kimi-k2.5", "Kimi-K2.5", 164000, 32000, true, true, true),
        (
            "kimi-k2-thinking",
            "Kimi-K2-Thinking",
            164000,
            32000,
            true,
            true,
            false,
        ),
        (
            "deepseek-v4-flash",
            "Deepseek-V4-Flash",
            1000000,
            50000,
            true,
            true,
            true,
        ),
        (
            "deepseek-v4.1-flash",
            "DeepSeek-V4.1-Flash",
            1000000,
            128000,
            true,
            true,
            true,
        ),
        (
            "deepseek-v4-pro",
            "DeepSeek-V4-Pro",
            1000000,
            128000,
            true,
            true,
            true,
        ),
        (
            "deepseek-v3-2-volc",
            "DeepSeek-V3.2",
            96000,
            32000,
            true,
            true,
            false,
        ),
        (
            "hunyuan-2.0-thinking",
            "Hunyuan-2.0-Thinking",
            128000,
            24000,
            true,
            true,
            false,
        ),
        (
            "hunyuan-chat",
            "Hunyuan-Turbos",
            200000,
            8192,
            true,
            true,
            false,
        ),
        (
            "hunyuan-image-alpha",
            "Hunyuan Image Alpha",
            0,
            0,
            true,
            true,
            true,
        ),
        (
            "hunyuan-image-alpha-edit",
            "Hunyuan Image Alpha Edit",
            0,
            0,
            true,
            true,
            true,
        ),
        (
            "space-bunny",
            "Space-Bunny",
            1000000,
            128000,
            true,
            true,
            true,
        ),
        (
            "step-5-preview",
            "Step-5-Preview",
            1000000,
            64000,
            true,
            true,
            true,
        ),
        (
            "mimo-v2.6-pro",
            "Xiaomi MiMo-V2.6-Pro",
            1000000,
            128000,
            true,
            true,
            true,
        ),
        (
            "minimax-m3.1-flash",
            "MiniMax-M3.1-Flash",
            1000000,
            128000,
            true,
            true,
            true,
        ),
        (
            "kimi-k3.1-pro",
            "Kimi-K3.1-Pro",
            1000000,
            32000,
            true,
            true,
            true,
        ),
        ("kling-video-v3", "Kling-Video-V3", 0, 0, true, true, true),
        ("minimax-video-h3", "MiniMax-H3", 0, 0, true, true, true),
    ];
    MODELS
        .iter()
        .map(|(id, name, input, output, tools, reasoning, images)| {
            json!({
                "id": id,
                "name": name,
                "maxInputTokens": input,
                "maxOutputTokens": output,
                "supportsToolCall": tools,
                "supportsReasoning": reasoning,
                "supportsImages": images,
            })
        })
        .collect()
}

/// Merge `models` from a `/v3/config` payload over the personal catalogue.
///
/// The official client merges by `id` and lets the remote fields override the
/// local ones. The remote catalogue carries the richer metadata the personal
/// endpoint omits (`reasoning`, `contextWindow`, `tags`, custom `url`/`api`),
/// so a matched entry is the local object with every remote field written over
/// it. Models only present locally are kept.
pub fn merge_product_models(models: Vec<Value>, config: &Value) -> Vec<Value> {
    let remote = config
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| config.get("availableModels").and_then(Value::as_array));
    let Some(remote) = remote else {
        return models;
    };
    let overlay: HashMap<&str, &Value> = remote
        .iter()
        .filter_map(|m| {
            let id = m.get("id").and_then(Value::as_str)?;
            Some((id, m))
        })
        .collect();
    models
        .into_iter()
        .map(|local| {
            let Some(remote) = local
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| overlay.get(id))
            else {
                return local;
            };
            let mut merged = local.as_object().cloned().unwrap_or_default();
            if let Some(remote) = remote.as_object() {
                for (key, value) in remote {
                    merged.insert(key.clone(), value.clone());
                }
            }
            Value::Object(merged)
        })
        .collect()
}

impl AppState {
    pub async fn test_account(&self, id: &str) -> Result<(u64, String), ApiError> {
        let acc = self.account(id).await.ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, "not_found", "account not found")
        })?;
        let acc = self.ensure_token(&acc).await?;
        let endpoint = acc
            .effective_endpoint(&self.config.upstream.endpoint)
            .to_string();
        let body = json!({
            "model": "auto",
            "messages": [{"role": "user", "content": "Reply with the single word: pong"}],
            "max_tokens": 16,
            "stream": true
        });
        let started = std::time::Instant::now();
        let conversation = ConversationIds::fresh();
        let default_domain = self.login_domain();
        let domain = acc.effective_domain(&default_domain).to_string();
        let resp = self
            .http
            .chat(
                &endpoint,
                &acc.access_token,
                &acc.uid,
                acc.enterprise_id.as_deref(),
                Some(&domain),
                "auto",
                &body,
                &conversation,
            )
            .await
            .map_err(|e| ApiError::upstream(StatusCode::BAD_GATEWAY, format!("{e:#}"), None))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let (msg, code) = parse_upstream_error(status, &text);
            self.mark_failure(&acc, status, &msg).await;
            return Err(ApiError::upstream(status, msg, code));
        }
        let mut stream = resp.bytes_stream();
        let first = stream.next().await;
        let latency = started.elapsed().as_millis() as u64;
        match first {
            Some(Ok(b)) => Ok((
                latency,
                String::from_utf8_lossy(&b).chars().take(200).collect(),
            )),
            Some(Err(e)) => Err(ApiError::upstream(
                StatusCode::BAD_GATEWAY,
                format!("stream error: {e}"),
                None,
            )),
            None => Err(ApiError::upstream(
                StatusCode::BAD_GATEWAY,
                "empty stream",
                None,
            )),
        }
    }
}

#[cfg(test)]
mod feature_tests {
    use super::*;
    use crate::store::Settings;

    fn credits_due(acc: &Account, settings: &Settings, now: i64) -> bool {
        AppState::credits_due(acc, settings, now)
    }

    fn account(id: &str) -> Account {
        let mut a = Account::new("acc".into(), "tok".into());
        a.id = id.into();
        a
    }

    #[test]
    fn checkin_due_respects_switch_skip_and_interval() {
        let now = 1_000_000_000i64;
        let mut s = Settings::default();
        let acc = account("a");
        assert!(!checkin_due(&acc, &s, now), "default off");

        s.checkin_enabled = true;
        assert!(checkin_due(&acc, &s, now));
        s.checkin_enabled = false;

        s.checkin_enabled = true;
        let mut skipped = acc.clone();
        skipped.checkin_skip_reason = Some("not_eligible".into());
        assert!(!checkin_due(&skipped, &s, now), "skip reason stops");

        let mut recent = acc.clone();
        recent.checkin_last_at = Some(now - 1000);
        assert!(!checkin_due(&recent, &s, now), "interval not elapsed");
        recent.checkin_last_at = Some(now - 3_600_000);
        assert!(checkin_due(&recent, &s, now), "interval elapsed");

        let mut done = acc.clone();
        done.checkin_last_date = Some(local_date(now));
        done.checkin_checked_in = Some(true);
        done.checkin_last_at = None;
        assert!(!checkin_due(&done, &s, now), "already checked in today");

        let mut disabled = acc.clone();
        disabled.enabled = false;
        assert!(!checkin_due(&disabled, &s, now));
        let mut invalid = acc.clone();
        invalid.invalid = true;
        assert!(!checkin_due(&invalid, &s, now));
    }

    #[test]
    fn credits_due_honors_interval_zero_and_snapshot() {
        let now = 1_000_000_000i64;
        let mut s = Settings::default();
        let acc = account("a");
        assert!(credits_due(&acc, &s, now));
        let mut recent = acc.clone();
        recent.credits_checked_at = Some(now - 1000);
        assert!(!credits_due(&recent, &s, now));
        recent.credits_checked_at = Some(now - 1_900_000);
        assert!(credits_due(&recent, &s, now));
        s.credits_refresh_interval_secs = 0;
        assert!(!credits_due(&acc, &s, now));
    }

    #[test]
    fn merges_remote_product_config_models_by_id() {
        let local = vec![
            json!({"id": "deepseek-v4.1-flash", "name": "Local", "supportsToolCall": true}),
            json!({"id": "local-only", "name": "Keep"}),
        ];
        let config = json!({
            "models": [
                {"id": "deepseek-v4.1-flash", "name": "Remote", "reasoning": {"effort": "high"}, "contextWindow": 1000000, "tags": ["craft"]},
                {"id": "remote-only", "name": "Ignored"}
            ]
        });
        let merged = merge_product_models(local, &config);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0]["name"], "Remote");
        assert_eq!(merged[0]["reasoning"]["effort"], "high");
        assert_eq!(merged[0]["contextWindow"], 1000000);
        assert_eq!(merged[0]["supportsToolCall"], true);
        assert_eq!(merged[1]["id"], "local-only");

        // No remote models: local catalogue is returned unchanged.
        let unchanged = merge_product_models(vec![json!({"id": "x"})], &json!({}));
        assert_eq!(unchanged[0]["id"], "x");
    }

    #[test]
    fn old_account_json_loads_without_new_fields() {
        let raw = r#"{"id":"a","name":"n","uid":"u","access_token":"t","expires_at":null,"refresh_expires_at":null,"endpoint":null,"enabled":true,"invalid":false,"cooldown_until":null,"last_error":null,"last_used_at":null,"last_refresh_at":null,"weight":1,"created_at":1,"stats":{"requests":0,"successes":0,"failures":0,"prompt_tokens":0,"completion_tokens":0,"total_latency_ms":0}}"#;
        let acc: Account = serde_json::from_str(raw).expect("old account");
        assert!(acc.checkin_last_at.is_none());
        assert!(acc.credits_left.is_none());
        assert!(!acc.credits_unlimited);
    }

    #[test]
    fn local_auth_sync_recovers_invalid_account_from_newer_refresh_token() {
        let dir = std::env::temp_dir().join(format!("wb-sync-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let local_at = make_test_jwt(2_000_000_000);
        let local_rt = make_test_jwt(2_100_000_000);
        let stale_at = make_test_jwt(1_000_000_000);
        let stale_rt = make_test_jwt(1_100_000_000);
        let auth_file = dir.join("workbuddy-desktop.info");
        let local = serde_json::json!({
            "account": {"uid": "u1", "nickname": "177****1628"},
            "auth": {
                "accessToken": local_at,
                "refreshToken": local_rt,
                "expiresAt": 2_000_000_000i64
            }
        });
        std::fs::write(&auth_file, serde_json::to_string(&local).unwrap()).expect("write auth");

        let mut cfg = Config::default();
        cfg.rotation.local_auth_path = Some(auth_file.to_string_lossy().into_owned());
        let mut store = Store::load(&dir).expect("load store");
        store.settings.local_auth_path = auth_file.to_string_lossy().into_owned();
        let mut acc = Account::new("177****1628".into(), stale_at);
        acc.uid = "u1".into();
        acc.refresh_token = Some(stale_rt);
        acc.expires_at = Some(1_000_000_000);
        acc.invalid = true;
        acc.last_error = Some("refresh token revoked".into());
        store.accounts.push(acc);
        store.save(&dir).expect("save store");

        let state = AppState {
            config: cfg,
            data_dir: dir.clone(),
            admin_token: "test".into(),
            store: RwLock::new(store),
            http: crate::upstream::UpstreamClient::new(Config::default().upstream).unwrap(),
            rr: AtomicUsize::new(0),
            models: RwLock::new(ModelCache::default()),
            refresh_lock: Mutex::new(()),
            save_lock: Mutex::new(()),
            dirty: AtomicBool::new(false),
            started_at: 0,
        };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            state.sync_local_auth().await;
            let restored = state.account("u1").await.expect("account");
            assert!(!restored.invalid, "invalid account should be recovered");
            assert_eq!(restored.access_token, local_at);
            assert_eq!(restored.refresh_token.as_deref(), Some(local_rt.as_str()));
            assert_eq!(restored.last_error, None);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_auth_sync_reads_archived_session_files() {
        let dir = std::env::temp_dir().join(format!("wb-sync-archive-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let active_at = make_test_jwt(2_000_000_000);
        let active_rt = make_test_jwt(2_100_000_000);
        let archived_at = make_test_jwt(3_000_000_000);
        let archived_rt = make_test_jwt(3_100_000_000);
        let stale_at = make_test_jwt(1_000_000_000);
        let stale_rt = make_test_jwt(1_100_000_000);
        let active_file = dir.join("workbuddy-desktop.info");
        let archived_file = dir.join("workbuddy-desktop.2026-12-27T05-03-36-023Z.6515.info");
        std::fs::write(
            &active_file,
            serde_json::to_string(&serde_json::json!({
                "account": {"uid": "u1", "nickname": "177****1628"},
                "auth": {
                    "accessToken": active_at,
                    "refreshToken": active_rt,
                    "expiresAt": 2_000_000_000i64
                }
            }))
            .unwrap(),
        )
        .expect("write active auth");
        std::fs::write(
            &archived_file,
            serde_json::to_string(&serde_json::json!({
                "account": {"uid": "u1", "nickname": "177****1628"},
                "auth": {
                    "accessToken": archived_at,
                    "refreshToken": archived_rt,
                    "expiresAt": 3_000_000_000i64
                }
            }))
            .unwrap(),
        )
        .expect("write archived auth");

        let mut cfg = Config::default();
        cfg.rotation.local_auth_path = Some(active_file.to_string_lossy().into_owned());
        let mut store = Store::load(&dir).expect("load store");
        store.settings.local_auth_path = active_file.to_string_lossy().into_owned();
        let mut acc = Account::new("177****1628".into(), stale_at);
        acc.uid = "u1".into();
        acc.refresh_token = Some(stale_rt);
        acc.expires_at = Some(1_000_000_000);
        acc.invalid = true;
        store.accounts.push(acc);
        store.save(&dir).expect("save store");

        let state = AppState {
            config: cfg,
            data_dir: dir.clone(),
            admin_token: "test".into(),
            store: RwLock::new(store),
            http: crate::upstream::UpstreamClient::new(Config::default().upstream).unwrap(),
            rr: AtomicUsize::new(0),
            models: RwLock::new(ModelCache::default()),
            refresh_lock: Mutex::new(()),
            save_lock: Mutex::new(()),
            dirty: AtomicBool::new(false),
            started_at: 0,
        };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            state.sync_local_auth().await;
            let restored = state.account("u1").await.expect("account");
            assert!(!restored.invalid, "invalid account should be recovered");
            assert_eq!(restored.access_token, archived_at);
            assert_eq!(
                restored.refresh_token.as_deref(),
                Some(archived_rt.as_str())
            );
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_test_jwt(exp: i64) -> String {
        use base64::Engine;
        let head = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"none","typ":"JWT"}"#);
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(format!(r#"{{"sub":"u1","exp":{exp}}}"#));
        format!("{head}.{body}.sig")
    }

    #[test]
    fn old_settings_json_loads_with_defaults() {
        let raw = r#"{"rotation_strategy":"round_robin","max_retries":3,"cooldown_secs":60,"failure_cooldown_secs":15,"refresh_before_secs":300,"sync_local_auth":true,"local_auth_path":"x","require_api_key":true,"default_model":"auto"}"#;
        let s: Settings = serde_json::from_str(raw).expect("old settings");
        assert!(!s.checkin_enabled);
        assert_eq!(s.checkin_interval_secs, 1800);
        assert_eq!(s.credits_refresh_interval_secs, 1800);
    }
}
