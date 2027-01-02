//! OpenAI Responses API (`POST /v1/responses`) compatibility layer.
//!
//! Codex CLI, the OpenAI Agents SDK and other newer clients speak the Responses
//! protocol (`input` items in, `output` items out, plus the `response.*` SSE
//! event family). The upstream gateway only implements streaming chat
//! completions, so this module translates in both directions:
//!
//! * request: `instructions` + `input[]` → `messages[]`, flat `tools[]` →
//!   chat `tools[]`, `max_output_tokens` → `max_tokens` /
//!   `max_completion_tokens`, `text.format` → `response_format`;
//! * response: aggregated chat completion → `output[]` items, streamed as
//!   `response.output_item.*` / `response.output_text.delta` events.
//!
//! Tool invocations the upstream leaves as DSML text are recovered with
//! [`TextToolCallScanner`], exactly as the chat endpoint does, so clients that
//! only read `function_call` items still see their tool calls.

use crate::api::openai::{stream_error_message, ChatAggregate};
use crate::conversation::ConversationIds;
use crate::error::{ApiError, ApiResult};
use crate::inband::{TextToolCall, TextToolCallScanner};
use crate::sanitize::{apply_chat_defaults, sanitize_chat_body};
use crate::sse::{sse_event, SseBuffer};
use crate::state::{now_ms, SharedState};
use crate::store::RequestRecord;
use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use futures_util::StreamExt;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Responses kept for `previous_response_id` replay. Clients that send the full
/// `input` every turn (Codex does) never touch this.
const HISTORY_LIMIT: usize = 64;
const RESPONSE_STORE_FILE: &str = "response_store.sqlite";

/// Two-tier response history: an in-process hot cache plus SQLite for restarts.
///
/// The cache is bounded by response count, while SQLite is pruned by age and
/// row count so a long-running proxy cannot grow without limit. Stores are
/// keyed by `(data_dir, database_path)` so tests and multiple instances never
/// share an in-memory cache accidentally.
struct ResponseStore {
    cache: Mutex<VecDeque<(String, Vec<Value>)>>,
    db: Mutex<Connection>,
}

impl ResponseStore {
    fn open(data_dir: &Path) -> anyhow::Result<Self> {
        let path = data_dir.join(RESPONSE_STORE_FILE);
        let db = Connection::open(&path)?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS responses (
                 id TEXT PRIMARY KEY,
                 messages TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 last_used_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_responses_last_used
                 ON responses(last_used_at);",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        // Bound disk usage on startup as well as after every write.
        prune_response_rows(&db)?;
        Ok(Self {
            cache: Mutex::new(VecDeque::new()),
            db: Mutex::new(db),
        })
    }

    fn load(&self, id: &str) -> Option<Vec<Value>> {
        if let Ok(mut guard) = self.cache.lock() {
            if let Some(pos) = guard.iter().position(|(key, _)| key == id) {
                let entry = guard.remove(pos)?;
                let messages = entry.1.clone();
                guard.push_back(entry);
                drop(guard);
                if let Ok(db) = self.db.lock() {
                    let _ = db.execute(
                        "UPDATE responses SET last_used_at = ?1 WHERE id = ?2",
                        params![now_ms(), id],
                    );
                }
                return Some(messages);
            }
        }
        let db = self.db.lock().ok()?;
        let raw: String = db
            .query_row(
                "SELECT messages FROM responses WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .ok()?;
        let messages: Vec<Value> = serde_json::from_str(&raw).ok()?;
        let _ = db.execute(
            "UPDATE responses SET last_used_at = ?1 WHERE id = ?2",
            params![now_ms(), id],
        );
        drop(db);
        if let Ok(mut guard) = self.cache.lock() {
            guard.push_back((id.to_string(), messages.clone()));
            while guard.len() > HISTORY_LIMIT {
                guard.pop_front();
            }
        }
        Some(messages)
    }

    fn save(&self, id: String, messages: Vec<Value>) {
        if id.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.cache.lock() {
            guard.push_back((id.clone(), messages.clone()));
            while guard.len() > HISTORY_LIMIT {
                guard.pop_front();
            }
        }
        let Ok(raw) = serde_json::to_string(&messages) else {
            return;
        };
        let Ok(db) = self.db.lock() else {
            return;
        };
        let now = now_ms();
        let _ = db.execute(
            "INSERT INTO responses(id, messages, created_at, last_used_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(id) DO UPDATE SET
                 messages = excluded.messages,
                 last_used_at = excluded.last_used_at",
            params![id, raw, now],
        );
        let _ = prune_response_rows(&db);
    }
}

fn prune_response_rows(db: &Connection) -> rusqlite::Result<()> {
    // Keep a bounded window: at most 30 days and 2,048 responses.
    let cutoff = now_ms().saturating_sub(30 * 24 * 60 * 60 * 1000);
    db.execute(
        "DELETE FROM responses WHERE last_used_at < ?1",
        params![cutoff],
    )?;
    db.execute(
        "DELETE FROM responses WHERE id IN (
             SELECT id FROM responses
             ORDER BY last_used_at DESC
             LIMIT -1 OFFSET 2048
         )",
        [],
    )?;
    Ok(())
}

type ResponseStoreMap = HashMap<PathBuf, std::sync::Arc<ResponseStore>>;

fn response_stores() -> &'static Mutex<ResponseStoreMap> {
    static STORES: OnceLock<Mutex<ResponseStoreMap>> = OnceLock::new();
    STORES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn response_store_for(data_dir: &Path) -> Option<std::sync::Arc<ResponseStore>> {
    let key = data_dir.join(RESPONSE_STORE_FILE);
    let mut stores = response_stores().lock().ok()?;
    if let Some(store) = stores.get(&key) {
        return Some(store.clone());
    }
    let store = match ResponseStore::open(data_dir) {
        Ok(store) => std::sync::Arc::new(store),
        Err(error) => {
            tracing::warn!(
                data_dir = %data_dir.display(),
                "failed to open response history store: {error:#}"
            );
            return None;
        }
    };
    stores.insert(key, store.clone());
    Some(store)
}

fn load_history(data_dir: &Path, id: &str) -> Option<Vec<Value>> {
    response_store_for(data_dir)?.load(id)
}

fn save_history(data_dir: &Path, id: String, messages: Vec<Value>) {
    if let Some(store) = response_store_for(data_dir) {
        store.save(id, messages);
    }
}

pub async fn create(
    State(state): State<SharedState>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(e) => {
            let status = e.status();
            return ApiError::new(
                status,
                "invalid_request_error",
                format!("invalid JSON body: {}", e.body_text()),
            )
            .into_response();
        }
    };
    let started = Instant::now();
    let requested = body
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let model = state.resolve_model(requested.as_deref()).await;
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let conversation = ConversationIds::from_request(&headers, &body);
    match response_impl(state.clone(), body, model.clone(), conversation).await {
        Ok(r) => r,
        Err(e) => {
            state
                .record_request(RequestRecord {
                    at: now_ms(),
                    model,
                    account_id: String::new(),
                    account_name: String::new(),
                    stream,
                    ok: false,
                    status: e.status.as_u16(),
                    latency_ms: started.elapsed().as_millis() as u64,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    credit: None,
                    cache_hit_tokens: 0,
                    cache_miss_tokens: 0,
                    cache_write_tokens: 0,
                    error: Some(e.message.clone()),
                })
                .await;
            e.into_response()
        }
    }
}

/// Response history is internal replay state; the API does not expose stored
/// response objects through GET.
pub async fn get(axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "invalid_request_error",
        format!("response {id} not found; response history is internal and not exposed"),
    )
    .into_response()
}

pub async fn delete(axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "invalid_request_error",
        format!("response {id} not found; response history is internal and not exposed"),
    )
    .into_response()
}

async fn response_impl(
    state: SharedState,
    body: Value,
    model: String,
    conversation: ConversationIds,
) -> ApiResult<Response> {
    let obj = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("request body must be a JSON object"))?;
    let client_stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let requested_effort = requested_reasoning_effort(obj);
    let upstream_effort = reasoning_effort(obj);
    let request_fields = obj.clone();
    let supports_reasoning = state.model_supports_reasoning(&model).await;
    let supports_images = state.model_supports_images(&model).await;

    let previous = obj
        .get("previous_response_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let history = previous
        .as_deref()
        .and_then(|id| load_history(&state.data_dir, id));
    if previous.is_some() && history.is_none() {
        // Preserve old behavior for clients that replay a full transcript and
        // mention a response id only as a hint; only a history-only reference
        // becomes a 404 (handled by build_messages).
        tracing::debug!(
            previous_response_id = previous.as_deref().unwrap_or_default(),
            "previous response history not found; using inline input"
        );
    }
    let mut messages = build_messages(obj, previous.as_deref(), history)?;
    let tool_ctx = obj.get("tools").map(convert_tools).unwrap_or_default();
    flatten_history_tool_calls(&mut messages, &tool_ctx);
    let history_prefix: Vec<Value> = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) != Some("system"))
        .cloned()
        .collect();

    let mut upstream_body = Map::new();
    upstream_body.insert("model".into(), Value::String(model.clone()));
    upstream_body.insert(
        "messages".into(),
        Value::Array(std::mem::take(&mut messages)),
    );
    // The upstream gateway only implements the streaming chat endpoint.
    upstream_body.insert("stream".into(), Value::Bool(true));
    copy_param(obj, &mut upstream_body, "temperature", "temperature");
    copy_param(obj, &mut upstream_body, "top_p", "top_p");
    copy_param(obj, &mut upstream_body, "user", "user");
    if let Some(limit) = obj.get("max_output_tokens").filter(|v| !v.is_null()) {
        let token_field = if uses_max_completion_tokens(&model) {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        upstream_body.insert(token_field.into(), limit.clone());
    }
    // `reasoning.effort` is the only reasoning knob chat understands. Without
    // this hop the client's "thinking level" silently collapses to the
    // upstream default, which is how a caller can believe it enabled thinking
    // mode while every request still asks for the cheapest dispatch.
    if let Some(effort) = upstream_effort {
        upstream_body.insert("reasoning_effort".into(), Value::String(effort.to_string()));
    }
    // `custom` tools (Codex's apply_patch is one) and `namespace` bundles do not
    // exist in the chat protocol, so custom ones are exposed as single-string
    // functions and their calls are turned back into custom_tool_call items.
    let chat_tools = tool_ctx.chat_tools.clone();
    if !chat_tools.is_empty() {
        upstream_body.insert("tools".into(), Value::Array(chat_tools.clone()));
        copy_param(
            obj,
            &mut upstream_body,
            "parallel_tool_calls",
            "parallel_tool_calls",
        );
        if let Some(choice) = obj
            .get("tool_choice")
            .and_then(|choice| convert_tool_choice(choice, &tool_ctx))
            .filter(|choice| tool_choice_targets_available(choice, &chat_tools))
        {
            upstream_body.insert("tool_choice".into(), choice);
        }
    }
    if let Some(format) = obj
        .get("text")
        .and_then(|t| t.get("format"))
        .and_then(convert_text_format)
    {
        upstream_body.insert("response_format".into(), format);
    }
    let mut upstream_body = Value::Object(upstream_body);
    if !supports_images {
        // The catalogue carries per-model media capability. Text-only models
        // reject image parts, so replace them with a clear placeholder rather
        // than failing the entire turn at the upstream.
        upstream_body = degrade_images(upstream_body);
    }
    apply_chat_defaults(&mut upstream_body, supports_reasoning);
    let sanitized = sanitize_chat_body(&mut upstream_body);
    if !sanitized.is_noop() {
        tracing::debug!(
            developer_roles = sanitized.developer_roles,
            scrubbed_strings = sanitized.scrubbed_strings,
            normalized_reasoning = sanitized.normalized_reasoning,
            model = %model,
            "rewrote responses request for upstream channel compatibility"
        );
    }

    let started = Instant::now();
    let (account, resp) = state
        .chat_with_rotation(&upstream_body, &model, &conversation)
        .await?;

    let response_id = format!("resp_{}", uuid::Uuid::new_v4().simple());
    let created = now_ms() / 1000;

    if client_stream {
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !content_type.contains("text/event-stream") {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let (msg, code) = crate::upstream::parse_upstream_error(status, &text);
            return Err(ApiError::upstream(
                if status.is_success() {
                    StatusCode::BAD_GATEWAY
                } else {
                    status
                },
                msg,
                code,
            ));
        }
        let account_id = account.id.clone();
        let account_name = account.name.clone();
        let body = stream_body(
            state.clone(),
            account_id,
            account_name,
            resp,
            model,
            response_id,
            created,
            started,
            history_prefix,
            tool_ctx.clone(),
            requested_effort.clone(),
            request_fields.clone(),
        );
        let mut res = Response::new(body);
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        res.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
        res.headers_mut()
            .insert("x-accel-buffering", HeaderValue::from_static("no"));
        return Ok(res);
    }

    let status = resp.status();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let (msg, code) = crate::upstream::parse_upstream_error(status, &text);
        return Err(ApiError::upstream(status, msg, code));
    }
    let mut agg = ChatAggregate::default();
    if content_type.contains("text/event-stream") {
        agg = crate::api::openai::aggregate_sse_text(&text)
            .map_err(|message| ApiError::upstream(StatusCode::BAD_GATEWAY, message, None))?;
    } else if let Ok(v) = serde_json::from_str::<Value>(&text) {
        if v.get("choices").is_some() {
            agg.apply(&v);
        } else {
            let (msg, code) = crate::upstream::parse_upstream_error(StatusCode::BAD_GATEWAY, &text);
            return Err(ApiError::upstream(StatusCode::BAD_GATEWAY, msg, code));
        }
    } else {
        let (msg, code) = crate::upstream::parse_upstream_error(StatusCode::BAD_GATEWAY, &text);
        return Err(ApiError::upstream(StatusCode::BAD_GATEWAY, msg, code));
    }
    agg.recover_inband_tool_calls();

    let mut calls = calls_of(&agg, &tool_ctx);
    for call in &mut calls {
        if call.is_custom() {
            call.arguments = json!({"input": call.payload()}).to_string();
        }
    }
    let metrics = crate::upstream::usage_metrics(agg.usage.as_ref());
    let usage = map_usage(agg.usage.as_ref());
    let truncated = is_truncated(agg.finish_reason.as_deref());
    let response_status = if truncated { "incomplete" } else { "completed" };
    let output = output_items(&agg.reasoning, &agg.content, &calls, response_status);
    let mut history = history_prefix;
    history.extend(assistant_messages(&agg.reasoning, &agg.content, &calls));
    save_history(&state.data_dir, response_id.clone(), history);

    let latency = started.elapsed().as_millis() as u64;
    state
        .record_request(RequestRecord {
            at: now_ms(),
            model: model.clone(),
            account_id: account.id.clone(),
            account_name: account.name.clone(),
            stream: false,
            ok: true,
            status: 200,
            latency_ms: latency,
            prompt_tokens: prompt_tokens(agg.usage.as_ref()),
            completion_tokens: completion_tokens(agg.usage.as_ref()),
            credit: metrics.credit,
            cache_hit_tokens: metrics.cache_hit_tokens,
            cache_miss_tokens: metrics.cache_miss_tokens,
            cache_write_tokens: metrics.cache_write_tokens,
            error: None,
        })
        .await;

    let mut body = response_with_request(
        &response_id,
        &model,
        created,
        response_status,
        output,
        usage,
        requested_effort.as_deref(),
        &request_fields,
    );
    if truncated {
        body["incomplete_details"] = json!({"reason": "max_output_tokens"});
    }
    Ok(Json(body).into_response())
}

fn copy_param(obj: &Map<String, Value>, out: &mut Map<String, Value>, from: &str, to: &str) {
    if let Some(v) = obj.get(from).filter(|v| !v.is_null()) {
        out.insert(to.to_string(), v.clone());
    }
}

/// OpenAI's reasoning-family models reject `max_tokens` in favour of
/// `max_completion_tokens`. Match the known o-series prefixes as well as the
/// newer reasoning ids (`gpt-5`, `o1`, `o3`, `o4`, ...).
fn uses_max_completion_tokens(model: &str) -> bool {
    let id = model
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    id.starts_with("o1")
        || id.starts_with("o3")
        || id.starts_with("o4")
        || id.starts_with("o5")
        || id.starts_with("gpt-5")
        || id.starts_with("gpt5")
}

/// Whether a model is known to accept image content parts. Unknown models are
/// treated as vision-capable so the proxy does not discard images merely
/// because the catalogue has not refreshed yet; a model explicitly marked
/// `supportsImages: false` is the only safe signal for downgrading.
pub(crate) fn model_supports_images_from_catalogue(models: &[Value], model: &str) -> bool {
    models
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(model))
        .and_then(|m| m.get("supportsImages").and_then(Value::as_bool))
        .unwrap_or(true)
}

/// Replace image content parts with descriptive text, preserving the order of
/// text parts. This lets a text-only upstream answer the question instead of
/// rejecting the whole request with a media error.
fn degrade_images(body: Value) -> Value {
    fn degrade(value: &mut Value) -> usize {
        match value {
            Value::Array(items) => {
                let mut changed = 0;
                for item in items.iter_mut() {
                    if matches!(
                        item.get("type").and_then(Value::as_str),
                        Some("image_url" | "input_image")
                    ) {
                        *item = json!({
                            "type": "text",
                            "text": "[image omitted: selected model does not support image input]"
                        });
                        changed += 1;
                    } else {
                        changed += degrade(item);
                    }
                }
                changed
            }
            Value::Object(obj) => obj.values_mut().map(degrade).sum(),
            _ => 0,
        }
    }
    let mut body = body;
    degrade(&mut body);
    body
}

/// Reasoning levels the chat upstream accepts.
///
/// `auto` is Responses/Codex's "let the server decide": it maps to no field at
/// all rather than to a guess, because the upstream's own default is already
/// the server deciding. Anything else outside this list is dropped instead of
/// forwarded, so one unknown label cannot turn into an opaque upstream 400.
const CHAT_REASONING_EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

/// `reasoning.effort` from a Responses request body, lower-cased and trimmed.
fn reasoning_effort(obj: &Map<String, Value>) -> Option<&'static str> {
    let raw = obj
        .get("reasoning")?
        .get("effort")
        .and_then(Value::as_str)?
        .trim();
    let lower = raw.to_ascii_lowercase();
    CHAT_REASONING_EFFORTS.iter().copied().find(|e| *e == lower)
}

/// The exact effort string to echo in the response envelope. Unlike the
/// upstream-facing value (which is restricted to accepted chat levels), this
/// preserves the caller's spelling, including `auto`/`none`/custom labels, so
/// the client can confirm which request it received.
fn requested_reasoning_effort(obj: &Map<String, Value>) -> Option<String> {
    let effort = obj.get("reasoning")?.get("effort")?.as_str()?.trim();
    (!effort.is_empty()).then(|| effort.to_string())
}

/// What the `response.reasoning` block should echo back.
fn reasoning_envelope(effort: Option<&str>) -> Value {
    json!({
        "effort": effort,
        "summary": Value::Null,
    })
}

/// Whether `needle` already appears as a contiguous run inside `haystack`.
fn contains_messages(haystack: &[Value], needle: &[Value]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Length of the longest suffix of `history` that is a prefix of `current`.
///
/// Clients that keep a sliding window send only the tail of the transcript
/// plus `previous_response_id`. The whole-history containment check fails
/// there, and blindly prepending history duplicated the overlapping turns.
/// Merging at this boundary prepends only what the client no longer has.
fn suffix_prefix_overlap(history: &[Value], current: &[Value]) -> usize {
    let max = history.len().min(current.len());
    (1..=max)
        .rev()
        .find(|&k| history[history.len() - k..] == current[..k])
        .unwrap_or(0)
}

/// Flatten `instructions` + `input[]` into chat `messages[]`.
fn build_messages(
    obj: &Map<String, Value>,
    previous: Option<&str>,
    history: Option<Vec<Value>>,
) -> ApiResult<Vec<Value>> {
    let mut messages: Vec<Value> = Vec::new();
    let instructions = obj
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(text) = instructions {
        messages.push(json!({"role": "system", "content": text}));
    }
    match obj.get("input") {
        Some(Value::String(text)) => messages.push(json!({"role": "user", "content": text})),
        Some(Value::Array(items)) => {
            // Tool images are relayed as a user message after the whole run of
            // tool outputs, never between a tool call and its sibling results:
            // the upstream rejects that shape as calls and results not matching.
            let mut pending_images = Vec::new();
            for item in items {
                if !is_tool_output_item(item) {
                    flush_tool_images(&mut messages, &mut pending_images);
                }
                push_input_item(item, &mut messages, &mut pending_images);
            }
            flush_tool_images(&mut messages, &mut pending_images);
        }
        Some(Value::Null) | None => {}
        _ => return Err(ApiError::bad_request("input must be a string or an array")),
    }
    if let Some(history) = history {
        let split = usize::from(
            messages
                .first()
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                == Some("system"),
        );
        let current = &messages[split..];
        // Some clients send the whole transcript *and* the previous
        // response id. Prepending the stored history in that case
        // duplicates the conversation on every turn, doubling the prompt
        // until the upstream truncates or the client compacts — the
        // classic long-session "gets dumber" shape.
        if !contains_messages(current, &history) {
            let overlap = suffix_prefix_overlap(&history, current);
            let mut merged: Vec<Value> = messages[..split].to_vec();
            merged.extend(history[..history.len() - overlap].iter().cloned());
            merged.extend(messages[split..].iter().cloned());
            messages = merged;
        }
    }
    if messages.is_empty() {
        return match previous {
            Some(prev) => Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                format!("previous_response_id {prev} not found"),
            )),
            None => Err(ApiError::bad_request(
                "input must contain at least one message",
            )),
        };
    }
    // Coding agents drive a tool loop: a turn that carries only prose ends the
    // client's turn and forces the user to type "继续". Models that hand control
    // back after every step need to be told the loop is theirs to finish.
    if has_tools(obj) && nudge_enabled() {
        let last_user = messages
            .iter()
            .rposition(|m| m.get("role").and_then(Value::as_str) == Some("user"));
        let nudge = json!({"role": "system", "content": CONTINUATION_NUDGE});
        match last_user {
            Some(idx) => messages.insert(idx + 1, nudge),
            None => messages.push(nudge),
        }
    }
    Ok(messages)
}

fn flatten_history_tool_calls(messages: &mut [Value], tool_ctx: &ToolCtx) {
    for message in messages {
        let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) else {
            continue;
        };
        for call in calls {
            let Some(function) = call.get_mut("function").and_then(Value::as_object_mut) else {
                continue;
            };
            let Some(name) = function.get("name").and_then(Value::as_str) else {
                continue;
            };
            let flattened = tool_ctx
                .by_name
                .get(name)
                .cloned()
                .unwrap_or_else(|| name.to_string());
            function.insert("name".into(), Value::String(flattened));
        }
    }
}

/// Whether the client advertised any tool at all.
fn has_tools(obj: &Map<String, Value>) -> bool {
    obj.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
}

/// `WB_RESPONSES_NUDGE=0` turns the continuation prompt off.
fn nudge_enabled() -> bool {
    !matches!(
        std::env::var("WB_RESPONSES_NUDGE").as_deref(),
        Ok("0") | Ok("false") | Ok("no") | Ok("off")
    )
}

const CONTINUATION_NUDGE: &str = "\
运行约束（自动化编码循环，务必遵守）：
1. 这是一次连续的代理回合,未完成任务时不要随便停下来。
2. 不要在回复里预告或复述“我正在…”“接下来我会…”。要做的动作直接作为工具调用发出。
3. 只有任务全部完成、并且已经用工具验证过结果之后，才可以输出不带工具调用的最终总结。
4. 需要修改文件时使用文件编辑工具；一次改不完就连续调用多次，不要中途停下来征求意见。
5. 补丁应用失败（上下文不匹配、范围过大）时，把改动拆成更小的 hunk 重新提交，不要放弃，也不要用文字解释失败原因代替重试。";

fn is_tool_output_item(item: &Value) -> bool {
    matches!(
        item.get("type").and_then(Value::as_str),
        Some("function_call_output" | "custom_tool_call_output" | "local_shell_call_output")
    )
}

/// Append the images collected from a run of tool outputs as one user message.
fn flush_tool_images(messages: &mut Vec<Value>, pending: &mut Vec<Value>) {
    if pending.is_empty() {
        return;
    }
    messages.push(json!({
        "role": "user",
        "content": Value::Array(std::mem::take(pending)),
    }));
}

fn push_input_item(item: &Value, messages: &mut Vec<Value>, pending_images: &mut Vec<Value>) {
    let Some(obj) = item.as_object() else {
        if let Some(text) = item.as_str() {
            messages.push(json!({"role": "user", "content": text}));
        }
        return;
    };
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("message");
    match kind {
        "message" => {
            let role = match obj.get("role").and_then(Value::as_str).unwrap_or("user") {
                "developer" => "system",
                other => other,
            };
            let content = convert_content(obj.get("content"));
            messages.push(json!({"role": role, "content": content}));
        }
        "custom_tool_call" => {
            // Custom tools travel as a free-form `input` string; the chat side
            // sees them through the single-string function wrapper.
            let mut name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            if let Some(namespace) = obj.get("namespace").and_then(Value::as_str) {
                name = format!("{namespace}__{name}");
            }
            let arguments = json!({
                "input": obj.get("input").cloned().unwrap_or_else(|| Value::String(String::new())),
            })
            .to_string();
            let call_id = call_id_of(obj).unwrap_or_else(|| "call_0".to_string());
            push_assistant_call(messages, name, arguments, call_id);
        }
        "function_call" | "local_shell_call" => {
            let default_name = if kind == "local_shell_call" {
                "local_shell"
            } else {
                "tool"
            };
            let mut name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(default_name)
                .to_string();
            if let Some(namespace) = obj.get("namespace").and_then(Value::as_str) {
                name = format!("{namespace}__{name}");
            }
            let arguments = match obj.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => match obj.get("action") {
                    Some(action) => action.to_string(),
                    None => "{}".to_string(),
                },
                Some(other) => other.to_string(),
            };
            let call_id = call_id_of(obj).unwrap_or_else(|| "call_0".to_string());
            push_assistant_call(messages, name, arguments, call_id);
        }
        "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
            let call_id = call_id_of(obj).unwrap_or_default();
            let output = obj.get("output").map(output_text).unwrap_or_default();
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": output,
            }));
            // Chat tool messages carry text only, so images returned by a tool
            // (Codex's view_image is the common case) are relayed as a following
            // user vision message. Dropping them here leaves the model blind to
            // screenshots even though the tool itself ran successfully.
            if let Some(value) = obj.get("output") {
                let images = output_images(value);
                if !images.is_empty() {
                    pending_images.push(json!({
                        "type": "text",
                        "text": format!("Images returned by tool call {call_id}:"),
                    }));
                    pending_images.extend(images);
                }
            }
        }
        "reasoning" => {
            let text = reasoning_item_text(obj);
            if !text.is_empty() {
                append_reasoning(messages, &text);
            }
        }
        _ => {
            if let Some(text) = obj.get("text").and_then(Value::as_str) {
                messages.push(json!({"role": "user", "content": text}));
            }
        }
    }
}

/// Extract the plain text of a Responses `reasoning` item.
///
/// Codex replays `{"type":"reasoning","summary":[{"type":"summary_text",...}]}`
/// on later turns. Folding that text into the preceding assistant message's
/// `reasoning_content` preserves the model's historical thoughts without
/// creating a message-role sequence the chat endpoint rejects.
fn reasoning_item_text(obj: &Map<String, Value>) -> String {
    let mut pieces = Vec::new();
    for key in ["summary", "content", "text"] {
        if let Some(value) = obj.get(key) {
            collect_reasoning_text(value, &mut pieces);
            if !pieces.is_empty() {
                break;
            }
        }
    }
    pieces.join("\n")
}

fn collect_reasoning_text(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => {
            for item in items {
                collect_reasoning_text(item, out);
            }
        }
        Value::Object(obj) => {
            for key in ["text", "thinking", "reasoning", "content"] {
                if let Some(value) = obj.get(key) {
                    let before = out.len();
                    collect_reasoning_text(value, out);
                    let useful = out[before..].iter().any(|piece| !piece.trim().is_empty());
                    while out.len() > before && out.last().is_some_and(|s| s.trim().is_empty()) {
                        out.pop();
                    }
                    if useful {
                        break;
                    }
                }
            }
        }
        _ => {}
    }
}

fn append_reasoning(messages: &mut Vec<Value>, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let duplicate = messages
        .iter()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
        .is_some_and(|m| {
            m.get("reasoning_content")
                .and_then(Value::as_str)
                .is_some_and(|existing| existing.split("\n\n").any(|old| old == text))
        });
    if duplicate {
        return;
    }
    if let Some(last) = messages.last_mut().and_then(Value::as_object_mut) {
        if last.get("role").and_then(Value::as_str) == Some("assistant") {
            let existing = last
                .get("reasoning_content")
                .and_then(Value::as_str)
                .unwrap_or("");
            if existing.is_empty() {
                last.insert("reasoning_content".into(), Value::String(text.to_string()));
            } else {
                last.insert(
                    "reasoning_content".into(),
                    Value::String(format!("{existing}\n\n{text}")),
                );
            }
            return;
        }
        if last.get("role").and_then(Value::as_str) == Some("user") {
            messages.push(json!({
                "role": "assistant",
                "content": Value::Null,
                "reasoning_content": text,
            }));
            return;
        }
    }
    if let Some(last) = messages
        .iter_mut()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
        .and_then(Value::as_object_mut)
    {
        let existing = last
            .get("reasoning_content")
            .and_then(Value::as_str)
            .unwrap_or("");
        if existing.is_empty() {
            last.insert("reasoning_content".into(), Value::String(text.to_string()));
        } else {
            last.insert(
                "reasoning_content".into(),
                Value::String(format!("{existing}\n\n{text}")),
            );
        }
        return;
    }
    messages.push(json!({
        "role": "assistant",
        "content": Value::Null,
        "reasoning_content": text,
    }));
}

/// Append one tool invocation to the assistant turn being rebuilt from history.
/// Consecutive calls merge into a single assistant message: chat requires one
/// message carrying every call of a turn.
fn push_assistant_call(
    messages: &mut Vec<Value>,
    name: String,
    arguments: String,
    call_id: String,
) {
    let call = json!({
        "id": call_id,
        "type": "function",
        "function": {"name": name, "arguments": arguments},
    });
    let merged = match messages.last_mut() {
        Some(last)
            if last.get("role").and_then(Value::as_str) == Some("assistant")
                && last.get("content").is_none_or(Value::is_null)
                && last.get("tool_calls").and_then(Value::as_array).is_some() =>
        {
            if let Some(list) = last.get_mut("tool_calls").and_then(Value::as_array_mut) {
                list.push(call.clone());
            }
            true
        }
        _ => false,
    };
    if !merged {
        messages.push(json!({
            "role": "assistant",
            "content": Value::Null,
            "tool_calls": [call],
        }));
    }
}

fn call_id_of(obj: &Map<String, Value>) -> Option<String> {
    obj.get("call_id")
        .and_then(Value::as_str)
        .or_else(|| obj.get("id").and_then(Value::as_str))
        .map(str::to_string)
}

fn output_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                let Some(text) = part
                    .get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
                else {
                    continue;
                };
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
            out
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Collect images embedded in a Responses tool output. Chat tool messages
/// cannot carry images portably, so callers relay them as a following user
/// message, as the Anthropic adapter does for `tool_result` images.
fn output_images(value: &Value) -> Vec<Value> {
    let Value::Array(parts) = value else {
        return Vec::new();
    };
    parts
        .iter()
        .filter_map(|part| match part.get("type").and_then(Value::as_str) {
            Some("input_image" | "image_url") => image_url_of(part)
                .map(|url| json!({"type": "image_url", "image_url": {"url": url}})),
            _ => None,
        })
        .collect()
}

fn image_url_of(part: &Value) -> Option<String> {
    match part.get("image_url") {
        Some(Value::String(url)) => Some(url.clone()),
        Some(Value::Object(obj)) => obj.get("url").and_then(Value::as_str).map(str::to_string),
        _ => part
            .get("file_id")
            .and_then(Value::as_str)
            .map(|id| format!("file:{id}")),
    }
}

fn convert_content(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(Value::String(s)) => Value::String(s.clone()),
        Some(Value::Array(parts)) => {
            let mut has_image = false;
            let mut pieces: Vec<Value> = Vec::new();
            for part in parts {
                match part.get("type").and_then(Value::as_str).unwrap_or("") {
                    "input_image" | "image_url" => {
                        if let Some(url) = image_url_of(part) {
                            has_image = true;
                            pieces.push(json!({"type": "image_url", "image_url": {"url": url}}));
                        }
                    }
                    "refusal" => {
                        if let Some(text) = part.get("refusal").and_then(Value::as_str) {
                            pieces.push(json!({"type": "text", "text": text}));
                        }
                    }
                    _ => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            pieces.push(json!({"type": "text", "text": text}));
                        }
                    }
                }
            }
            if has_image {
                Value::Array(pieces)
            } else {
                let mut flat = String::new();
                for piece in &pieces {
                    if let Some(text) = piece.get("text").and_then(Value::as_str) {
                        if !flat.is_empty() {
                            flat.push('\n');
                        }
                        flat.push_str(text);
                    }
                }
                Value::String(flat)
            }
        }
        Some(other) => other.clone(),
    }
}

#[derive(Debug, Clone, Default)]
struct ToolCtx {
    /// Flattened chat name → original Responses tool metadata.
    chat_to_spec: HashMap<String, ToolSpec>,
    /// Original tool names → flattened chat names (including custom/namespace).
    by_name: HashMap<String, String>,
    chat_tools: Vec<Value>,
}

#[derive(Debug, Clone)]
struct ToolSpec {
    namespace: Option<String>,
    name: String,
    kind: ToolKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolKind {
    Function,
    Custom,
}

/// Responses tools are flat (`{type, name, parameters}`); chat wants them nested
/// under `function`. `custom` tools are exposed as single-string functions,
/// `namespace` bundles are flattened to `namespace__tool` (hashed when longer
/// than the 64-character chat name limit), and built-in tools are represented
/// by a proxy function when they have a name in the wire payload.
fn convert_tools(tools: &Value) -> ToolCtx {
    let mut ctx = ToolCtx::default();
    let Some(array) = tools.as_array() else {
        return ctx;
    };
    let mut seen = std::collections::HashSet::new();
    for tool in array {
        let kind = tool
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("function");
        if kind == "namespace" {
            let Some(namespace) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(children) = tool.get("tools").and_then(Value::as_array) else {
                continue;
            };
            for child in children {
                let child_kind = child
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("function");
                let Some(child_name) = child.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if !matches!(child_kind, "function" | "custom") {
                    continue;
                }
                let flat = format!("{namespace}__{child_name}");
                let chat_name = fit_tool_name(&flat);
                if !seen.insert(chat_name.clone()) {
                    continue;
                }
                let spec_kind = if child_kind == "custom" {
                    ToolKind::Custom
                } else {
                    ToolKind::Function
                };
                ctx.chat_to_spec.insert(
                    chat_name.clone(),
                    ToolSpec {
                        namespace: Some(namespace.to_string()),
                        name: child_name.to_string(),
                        kind: spec_kind,
                    },
                );
                ctx.by_name.insert(flat, chat_name.clone());
                ctx.by_name
                    .insert(child_name.to_string(), chat_name.clone());
                let spec = if spec_kind == ToolKind::Custom {
                    custom_tool_as_function(child, &chat_name)
                } else {
                    function_tool_as_chat(child, &chat_name)
                };
                ctx.chat_tools_push(spec);
            }
            continue;
        }

        let default_name = match kind {
            "local_shell" => Some("local_shell"),
            "tool_search" => Some("tool_search"),
            "web_search" => Some("web_search"),
            "computer_use" => Some("computer_use"),
            _ => None,
        };
        let original_name = tool.get("name").and_then(Value::as_str).or(default_name);
        let Some(original_name) = original_name else {
            continue;
        };
        let (spec_kind, chat_name) = match kind {
            "custom" => (ToolKind::Custom, fit_tool_name(original_name)),
            "function" | "local_shell" | "tool_search" | "web_search" | "computer_use" => {
                (ToolKind::Function, fit_tool_name(original_name))
            }
            _ => continue,
        };
        if !seen.insert(chat_name.clone()) {
            continue;
        }
        ctx.chat_to_spec.insert(
            chat_name.clone(),
            ToolSpec {
                namespace: None,
                name: original_name.to_string(),
                kind: spec_kind,
            },
        );
        ctx.by_name
            .insert(original_name.to_string(), chat_name.clone());
        let spec = if spec_kind == ToolKind::Custom {
            custom_tool_as_function(tool, &chat_name)
        } else {
            function_tool_as_chat(tool, &chat_name)
        };
        ctx.chat_tools_push(spec);
    }
    ctx
}

impl ToolCtx {
    fn chat_tools_push(&mut self, value: Value) {
        self.chat_tools.push(value);
    }
}

fn fit_tool_name(name: &str) -> String {
    if name.len() <= 64 {
        return name.to_string();
    }
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
        if out.len() >= 64 {
            break;
        }
    }
    out
}

fn function_tool_as_chat(tool: &Value, chat_name: &str) -> Value {
    let kind = tool
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("function");
    let mut function = Map::new();
    function.insert("name".into(), Value::String(chat_name.to_string()));
    if let Some(desc) = tool.get("description").and_then(Value::as_str) {
        function.insert("description".into(), Value::String(desc.to_string()));
    }
    function.insert(
        "parameters".into(),
        tool.get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
    );
    if kind == "local_shell" {
        function
            .entry("description")
            .or_insert_with(|| Value::String("Execute a local shell command".into()));
        if !function
            .get("parameters")
            .and_then(Value::as_object)
            .is_some_and(|p| !p.is_empty())
        {
            function.insert(
                "parameters".into(),
                json!({
                    "type": "object",
                    "properties": {
                        "command": {"type": "string", "description": "Shell command to execute"}
                    },
                    "required": ["command"]
                }),
            );
        }
    } else if kind == "web_search" {
        function
            .entry("description")
            .or_insert_with(|| Value::String("Search the web".into()));
        function.insert(
            "parameters".into(),
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query"}
                },
                "required": ["query"]
            }),
        );
    } else if kind == "tool_search" {
        function
            .entry("description")
            .or_insert_with(|| Value::String("Search available tools".into()));
        function.insert(
            "parameters".into(),
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Tool search query"}
                },
                "required": ["query"]
            }),
        );
    }
    if let Some(strict) = tool.get("strict").and_then(Value::as_bool) {
        function.insert("strict".into(), Value::Bool(strict));
    }
    json!({"type": "function", "function": Value::Object(function)})
}

fn custom_tool_as_function(tool: &Value, name: &str) -> Value {
    let mut description = tool
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    description.push_str(
        "\n\n把完整的调用载荷原样放进 `input` 字段（字符串），不要改写成 JSON 结构或加代码围栏。",
    );
    if let Some(format) = tool.get("format") {
        if let Some(definition) = format.get("definition").and_then(Value::as_str) {
            let syntax = format
                .get("syntax")
                .and_then(Value::as_str)
                .unwrap_or("grammar");
            description.push_str("\n\n`input` 必须匹配以下 ");
            description.push_str(syntax);
            description.push_str(" 语法：\n");
            description.push_str(definition);
        }
    }
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": {
                "type": "object",
                "properties": {
                    "input": {
                        "type": "string",
                        "description": "工具载荷原文（free-form）"
                    }
                },
                "required": ["input"],
                "additionalProperties": false
            }
        }
    })
}

fn convert_tool_choice(choice: &Value, ctx: &ToolCtx) -> Option<Value> {
    match choice {
        Value::String(s) => Some(Value::String(s.clone())),
        Value::Object(obj) => {
            if obj.get("type").and_then(Value::as_str) == Some("function")
                && obj.get("name").is_none()
                && obj.get("function").is_none()
            {
                return None;
            }
            if let Some(name) = obj.get("name").and_then(Value::as_str) {
                let name = ctx.by_name.get(name).map(String::as_str).unwrap_or(name);
                return Some(json!({"type": "function", "function": {"name": name}}));
            }
            if let Some(name) = obj
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
            {
                let name = ctx.by_name.get(name).map(String::as_str).unwrap_or(name);
                return Some(json!({"type": "function", "function": {"name": name}}));
            }
            None
        }
        _ => None,
    }
}

fn tool_choice_targets_available(choice: &Value, tools: &[Value]) -> bool {
    let Some(name) = choice
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
    else {
        return true;
    };
    tools
        .iter()
        .any(|tool| tool["function"]["name"].as_str() == Some(name))
}

fn convert_text_format(format: &Value) -> Option<Value> {
    match format.get("type").and_then(Value::as_str) {
        Some("json_schema") => {
            let mut schema = Map::new();
            if let Some(name) = format.get("name") {
                schema.insert("name".into(), name.clone());
            }
            if let Some(strict) = format.get("strict") {
                schema.insert("strict".into(), strict.clone());
            }
            schema.insert(
                "schema".into(),
                format.get("schema").cloned().unwrap_or(Value::Null),
            );
            Some(json!({"type": "json_schema", "json_schema": Value::Object(schema)}))
        }
        Some("json_object") => Some(json!({"type": "json_object"})),
        Some("text") | None => None,
        _ => None,
    }
}

fn map_usage(usage: Option<&Value>) -> Value {
    let Some(usage) = usage else {
        return json!({
            "input_tokens": 0,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 0,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 0,
        });
    };
    let input = usage
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = usage
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| usage.get("cached_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let reasoning = usage
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| usage.get("reasoning_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let cached = cached.min(input);
    let reasoning = reasoning.min(output);
    json!({
        "input_tokens": input,
        "input_tokens_details": {"cached_tokens": cached},
        "output_tokens": output,
        "output_tokens_details": {"reasoning_tokens": reasoning},
        "total_tokens": input + output,
    })
}

fn prompt_tokens(usage: Option<&Value>) -> u64 {
    usage
        .and_then(|u| u.get("prompt_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn completion_tokens(usage: Option<&Value>) -> u64 {
    usage
        .and_then(|u| u.get("completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn is_truncated(finish_reason: Option<&str>) -> bool {
    matches!(finish_reason, Some("length") | Some("max_tokens"))
}

struct Call {
    id: String,
    /// Name sent to / received from the chat upstream (flattened/hashed).
    chat_name: String,
    name: String,
    arguments: String,
    kind: ToolKind,
    namespace: Option<String>,
}

impl Call {
    /// Free-form payload of a custom tool: `{"input": "..."}` flattened back to
    /// the raw text the client expects.
    fn payload(&self) -> String {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&self.arguments) {
            if let Some(Value::String(input)) = map.get("input") {
                return input.clone();
            }
        }
        self.arguments.clone()
    }

    fn is_custom(&self) -> bool {
        self.kind == ToolKind::Custom
    }
}

fn calls_of(agg: &ChatAggregate, ctx: &ToolCtx) -> Vec<Call> {
    agg.tool_calls
        .values()
        .filter(|c| !c.name.is_empty())
        .map(|c| {
            let resolved = resolve_call(ctx, &c.name);
            Call {
                id: format!("call_{}", uuid::Uuid::new_v4().simple()),
                chat_name: resolved
                    .map(|(key, _)| key.clone())
                    .unwrap_or_else(|| c.name.clone()),
                kind: resolved
                    .map(|(_, spec)| spec.kind)
                    .unwrap_or(ToolKind::Function),
                namespace: resolved.and_then(|(_, spec)| spec.namespace.clone()),
                name: resolved
                    .map(|(_, spec)| spec.name.clone())
                    .unwrap_or_else(|| c.name.clone()),
                arguments: if c.arguments.is_empty() {
                    "{}".to_string()
                } else {
                    c.arguments.clone()
                },
            }
        })
        .collect()
}

/// Resolve a model-emitted tool name back to its declared Responses spec.
///
/// Exact flattened names win. Models sometimes drop the namespace prefix or
/// flatten it with an underscore; the fallback maps those back to the original
/// tool/namespace pair so MCP calls still reach the client.
fn resolve_call<'a>(ctx: &'a ToolCtx, emitted: &str) -> Option<(&'a String, &'a ToolSpec)> {
    if let Some(spec) = ctx.chat_to_spec.get(emitted) {
        let key = ctx
            .chat_to_spec
            .get_key_value(emitted)
            .map(|(key, _)| key)?;
        return Some((key, spec));
    }
    let tail = emitted.rsplit("__").next().unwrap_or(emitted);
    let mut matches = ctx
        .chat_to_spec
        .iter()
        .filter(|(_, spec)| spec.name == emitted || spec.name == tail);
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first)
}

fn assistant_messages(reasoning: &str, content: &str, calls: &[Call]) -> Vec<Value> {
    let mut out = Vec::new();
    if !content.is_empty() {
        let mut message = json!({"role": "assistant", "content": content});
        if !reasoning.is_empty() {
            message["reasoning_content"] = Value::String(reasoning.to_string());
        }
        out.push(message);
    }
    if !calls.is_empty() {
        let tool_calls: Vec<Value> = calls
            .iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "type": "function",
                    "function": {"name": c.chat_name, "arguments": c.arguments},
                })
            })
            .collect();
        let mut message = json!({
            "role": "assistant",
            "content": Value::Null,
            "tool_calls": tool_calls,
        });
        if !reasoning.is_empty() && content.is_empty() {
            message["reasoning_content"] = Value::String(reasoning.to_string());
        }
        out.push(message);
    }
    if out.is_empty() && !reasoning.is_empty() {
        out.push(json!({
            "role": "assistant",
            "content": Value::Null,
            "reasoning_content": reasoning,
        }));
    }
    out
}

fn message_item(item_id: &str, text: &str, status: &str) -> Value {
    json!({
        "id": item_id,
        "type": "message",
        "status": status,
        "role": "assistant",
        "content": [{"type": "output_text", "text": text, "annotations": []}],
    })
}

/// A `reasoning` output item carrying only the plain-text summary the upstream
/// actually produced. `encrypted_content` is deliberately absent rather than
/// empty: fabricating an opaque blob the client will echo back would promise a
/// round-trip we cannot honour (chat has nowhere to put it).
fn reasoning_item(item_id: &str, text: &str, status: &str) -> Value {
    let summary = if text.is_empty() {
        json!([])
    } else {
        json!([{"type": "summary_text", "text": text}])
    };
    json!({
        "id": item_id,
        "type": "reasoning",
        "status": status,
        "summary": summary,
    })
}

fn function_call_item(item_id: &str, call: &Call, status: &str) -> Value {
    let mut item = json!({
        "id": item_id,
        "type": "function_call",
        "status": status,
        "call_id": call.id,
        "name": call.name,
        "arguments": call.arguments,
    });
    if let Some(namespace) = &call.namespace {
        item["namespace"] = Value::String(namespace.clone());
    }
    item
}

fn custom_tool_call_item(item_id: &str, call: &Call, status: &str) -> Value {
    let mut item = json!({
        "id": item_id,
        "type": "custom_tool_call",
        "status": status,
        "call_id": call.id,
        "name": call.name,
        "input": call.payload(),
    });
    if let Some(namespace) = &call.namespace {
        item["namespace"] = Value::String(namespace.clone());
    }
    item
}

/// Pick the item shape the client declared for this tool.
fn tool_item(item_id: &str, call: &Call, status: &str) -> Value {
    if call.is_custom() {
        custom_tool_call_item(item_id, call, status)
    } else {
        function_call_item(item_id, call, status)
    }
}

fn output_items(reasoning: &str, content: &str, calls: &[Call], status: &str) -> Value {
    let mut items = Vec::new();
    if !reasoning.is_empty() {
        items.push(reasoning_item(
            &format!("rs_{}", uuid::Uuid::new_v4().simple()),
            reasoning,
            status,
        ));
    }
    if !content.is_empty() {
        items.push(message_item(
            &format!("msg_{}", uuid::Uuid::new_v4().simple()),
            content,
            status,
        ));
    }
    for call in calls {
        items.push(tool_item(
            &format!("fc_{}", uuid::Uuid::new_v4().simple()),
            call,
            status,
        ));
    }
    if items.is_empty() {
        items.push(message_item(
            &format!("msg_{}", uuid::Uuid::new_v4().simple()),
            "",
            status,
        ));
    }
    Value::Array(items)
}

fn base_response(
    id: &str,
    model: &str,
    created: i64,
    status: &str,
    output: Value,
    usage: Value,
    effort: Option<&str>,
) -> Value {
    json!({
        "id": id,
        "object": "response",
        "created_at": created,
        "completed_at": if status == "in_progress" || status == "failed" {
            Value::Null
        } else {
            json!(now_ms() / 1000)
        },
        "status": status,
        "model": model,
        "output": output,
        "usage": usage,
        "error": Value::Null,
        "incomplete_details": Value::Null,
        "instructions": Value::Null,
        "max_output_tokens": Value::Null,
        "parallel_tool_calls": true,
        "previous_response_id": Value::Null,
        "store": false,
        "temperature": 1.0,
        "top_p": 1.0,
        "tool_choice": "auto",
        "tools": [],
        "truncation": "disabled",
        "user": Value::Null,
        "metadata": {},
        "reasoning": reasoning_envelope(effort),
        "text": {"format": {"type": "text"}},
    })
}

fn apply_response_request_fields(response: &mut Value, obj: &Map<String, Value>) {
    let Some(meta) = response.as_object_mut() else {
        return;
    };
    if let Some(previous) = obj.get("previous_response_id").filter(|v| !v.is_null()) {
        meta.insert("previous_response_id".into(), previous.clone());
    }
    if let Some(limit) = obj.get("max_output_tokens").filter(|v| !v.is_null()) {
        meta.insert("max_output_tokens".into(), limit.clone());
    }
    if let Some(instructions) = obj.get("instructions").filter(|v| !v.is_null()) {
        meta.insert("instructions".into(), instructions.clone());
    }
    if let Some(parallel) = obj.get("parallel_tool_calls").filter(|v| !v.is_null()) {
        meta.insert("parallel_tool_calls".into(), parallel.clone());
    }
    if let Some(choice) = obj.get("tool_choice").filter(|v| !v.is_null()) {
        meta.insert("tool_choice".into(), choice.clone());
    }
    if let Some(temperature) = obj.get("temperature").filter(|v| !v.is_null()) {
        meta.insert("temperature".into(), temperature.clone());
    }
    if let Some(top_p) = obj.get("top_p").filter(|v| !v.is_null()) {
        meta.insert("top_p".into(), top_p.clone());
    }
    if let Some(user) = obj.get("user").filter(|v| !v.is_null()) {
        meta.insert("user".into(), user.clone());
    }
    if let Some(metadata) = obj.get("metadata").filter(|v| !v.is_null()) {
        meta.insert("metadata".into(), metadata.clone());
    }
    if let Some(truncation) = obj.get("truncation").filter(|v| !v.is_null()) {
        meta.insert("truncation".into(), truncation.clone());
    }
    if let Some(text) = obj.get("text").filter(|v| !v.is_null()) {
        meta.insert("text".into(), text.clone());
    }
    if let Some(reasoning) = obj.get("reasoning").filter(|v| !v.is_null()) {
        let mut envelope = meta
            .get("reasoning")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(summary) = reasoning.get("summary").filter(|v| !v.is_null()) {
            envelope.insert("summary".into(), summary.clone());
        }
        meta.insert("reasoning".into(), Value::Object(envelope));
    }
}

#[allow(clippy::too_many_arguments)]
fn response_with_request(
    id: &str,
    model: &str,
    created: i64,
    status: &str,
    output: Value,
    usage: Value,
    effort: Option<&str>,
    request: &Map<String, Value>,
) -> Value {
    let mut response = base_response(id, model, created, status, output, usage, effort);
    apply_response_request_fields(&mut response, request);
    response
}

fn event(name: &str, data: Value) -> Bytes {
    Bytes::from(sse_event(name, &data.to_string()))
}

#[cfg(test)]
fn sse_payloads(body: &str) -> Vec<(String, Value)> {
    body.split("\n\n")
        .filter(|frame| !frame.trim().is_empty())
        .filter_map(|frame| {
            let mut event = String::new();
            let mut data = None;
            for line in frame.lines() {
                if let Some(value) = line.strip_prefix("event:") {
                    event = value.trim().to_string();
                } else if let Some(value) = line.strip_prefix("data:") {
                    data = serde_json::from_str::<Value>(value.trim()).ok();
                }
            }
            data.map(|value| (event, value))
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn stream_body(
    state: SharedState,
    account_id: String,
    account_name: String,
    resp: reqwest::Response,
    model: String,
    response_id: String,
    created: i64,
    started: Instant,
    history_prefix: Vec<Value>,
    tool_ctx: ToolCtx,
    requested_effort: Option<String>,
    request_fields: Map<String, Value>,
) -> Body {
    let stream = async_stream::stream! {
        let empty_usage = map_usage(None);
        let requested_effort = requested_effort.as_deref();
        let created_response = response_with_request(
            &response_id,
            &model,
            created,
            "in_progress",
            json!([]),
            Value::Null,
            requested_effort,
            &request_fields,
        );
        let mut created_event = created_response.clone();
        if let Some(obj) = created_event.as_object_mut() {
            obj.insert("usage".into(), Value::Null);
        }
        yield Ok::<Bytes, std::io::Error>(event(
            "response.created",
            json!({"type": "response.created", "response": created_event}),
        ));
        yield Ok(event(
            "response.in_progress",
            json!({"type": "response.in_progress", "response": created_response}),
        ));

        let message_item_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
        let reasoning_item_id = format!("rs_{}", uuid::Uuid::new_v4().simple());
        let mut reasoning_started = false;
        let mut reasoning_done = false;
        let mut reasoning_text = String::new();
        let mut text_started = false;
        // Item order is reasoning → message → tool calls; the indexes have to
        // match the final `output[]` array or clients mis-parent their events.
        let mut text_index = 0usize;
        let mut output: Vec<Value> = Vec::new();
        // Closing events for the reasoning item, emitted as soon as the model
        // moves on to visible text so each item's events stay contiguous.
        let reasoning_done_events = |item_id: &str, text: &str, status: &str| -> [Bytes; 3] {
            [
                event(
                    "response.reasoning_summary_text.done",
                    json!({
                        "type": "response.reasoning_summary_text.done",
                        "item_id": item_id,
                        "output_index": 0,
                        "summary_index": 0,
                        "text": text,
                    }),
                ),
                event(
                    "response.reasoning_summary_part.done",
                    json!({
                        "type": "response.reasoning_summary_part.done",
                        "item_id": item_id,
                        "output_index": 0,
                        "summary_index": 0,
                        "part": {"type": "summary_text", "text": text},
                    }),
                ),
                event(
                    "response.output_item.done",
                    json!({
                        "type": "response.output_item.done",
                        "output_index": 0,
                        "item": reasoning_item(item_id, text, status),
                    }),
                ),
            ]
        };
        let mut full_text = String::new();
        let mut parser = SseBuffer::new();
        let mut upstream = resp.bytes_stream();
        let mut scanner = TextToolCallScanner::new();
        let mut recovered: Vec<TextToolCall> = Vec::new();
        let mut agg = ChatAggregate::default();
        let mut usage: Option<Value> = None;
        let mut failed: Option<String> = None;
        let mut completed = false;

        const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
        let mut last_event = Instant::now();
        loop {
            let chunk = tokio::select! {
                chunk = upstream.next() => chunk,
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(
                    last_event + KEEPALIVE_INTERVAL
                )) => {
                    if !completed {
                        let response = response_with_request(
                            &response_id,
                            &model,
                            created,
                            "in_progress",
                            json!([]),
                            Value::Null,
                            requested_effort,
                            &request_fields,
                        );
                        yield Ok::<Bytes, std::io::Error>(event(
                            "response.in_progress",
                            json!({"type": "response.in_progress", "response": response}),
                        ));
                        last_event = Instant::now();
                    }
                    continue;
                }
            };
            let Some(chunk) = chunk else { break };
            match chunk {
                Ok(bytes) => {
                    for data in parser.push(&bytes) {
                        if data == "[DONE]" {
                            continue;
                        }
                        let Ok(v) = serde_json::from_str::<Value>(&data) else {
                            continue;
                        };
                        if let Some(queue) = crate::upstream::parse_queue_error(&v) {
                            let payload = json!({
                                "type": "response.failed",
                                "response": response_with_request(
                                    &response_id,
                                    &model,
                                    created,
                                    "failed",
                                    json!([]),
                                    map_usage(usage.as_ref()),
                                    requested_effort,
                                    &request_fields,
                                ),
                                "error": {
                                    "code": queue.code.to_string(),
                                    "message": queue.message.clone(),
                                    "retry_after": queue.retry_after,
                                },
                            });
                            failed = Some(queue.message);
                            yield Ok::<Bytes, std::io::Error>(event("response.failed", payload));
                            completed = true;
                            break;
                        }
                        if let Some(message) = stream_error_message(&v) {
                            let payload = json!({
                                "type": "response.failed",
                                "response": response_with_request(
                                    &response_id,
                                    &model,
                                    created,
                                    "failed",
                                    json!([]),
                                    map_usage(usage.as_ref()),
                                    requested_effort,
                                    &request_fields,
                                ),
                                "error": {"code": "upstream_error", "message": message.clone()},
                            });
                            failed = Some(message);
                            yield Ok::<Bytes, std::io::Error>(event("response.failed", payload));
                            // A failed response is terminal: do not fall through
                            // to the normal output/completed sequence below, or
                            // the client sees a completed response carrying
                            // partial text after the error.
                            completed = true;
                            break;
                        }
                        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                            usage = Some(u.clone());
                        }
                        agg.apply(&v);
                        let delta = v
                            .get("choices")
                            .and_then(|c| c.get(0))
                            .and_then(|c| c.get("delta"));
                        let Some(delta) = delta else { continue };
                        if let Some(reasoning) = delta
                            .get("reasoning_content")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            // A real `reasoning` item, without `encrypted_content`:
                            // the upstream only hands back plain text, so claiming
                            // a decryptable blob would be a lie the client echoes
                            // back to us next turn.
                            if !reasoning_started && !text_started {
                                reasoning_started = true;
                                yield Ok::<Bytes, std::io::Error>(event(
                                    "response.output_item.added",
                                    json!({
                                        "type": "response.output_item.added",
                                        "output_index": 0,
                                        "item": reasoning_item(&reasoning_item_id, "", "in_progress"),
                                    }),
                                ));
                                yield Ok(event(
                                    "response.reasoning_summary_part.added",
                                    json!({
                                        "type": "response.reasoning_summary_part.added",
                                        "item_id": reasoning_item_id,
                                        "output_index": 0,
                                        "summary_index": 0,
                                        "part": {"type": "summary_text", "text": ""},
                                    }),
                                ));
                            }
                            if reasoning_started {
                                reasoning_text.push_str(reasoning);
                                yield Ok(event(
                                    "response.reasoning_summary_text.delta",
                                    json!({
                                        "type": "response.reasoning_summary_text.delta",
                                        "item_id": reasoning_item_id,
                                        "output_index": 0,
                                        "summary_index": 0,
                                        "delta": reasoning,
                                    }),
                                ));
                            }
                        }
                        let Some(content) = delta.get("content").and_then(Value::as_str) else {
                            continue;
                        };
                        if content.is_empty() {
                            continue;
                        }
                        let (visible, calls) = scanner.push(content);
                        recovered.extend(calls);
                        if visible.is_empty() {
                            continue;
                        }
                        // Visible text means the thinking phase ended: close the
                        // reasoning item before opening the message item.
                        if reasoning_started && !reasoning_done {
                            reasoning_done = true;
                            for e in reasoning_done_events(
                                &reasoning_item_id,
                                &reasoning_text,
                                "completed",
                            ) {
                                yield Ok::<Bytes, std::io::Error>(e);
                            }
                            output.push(reasoning_item(
                                &reasoning_item_id,
                                &reasoning_text,
                                "completed",
                            ));
                        }
                        if !text_started {
                            text_started = true;
                            text_index = output.len();
                            yield Ok::<Bytes, std::io::Error>(event(
                                "response.output_item.added",
                                json!({
                                    "type": "response.output_item.added",
                                    "output_index": text_index,
                                    "item": message_item(&message_item_id, "", "in_progress"),
                                }),
                            ));
                            yield Ok(event(
                                "response.content_part.added",
                                json!({
                                    "type": "response.content_part.added",
                                    "item_id": message_item_id,
                                    "output_index": text_index,
                                    "content_index": 0,
                                    "part": {"type": "output_text", "text": "", "annotations": []},
                                }),
                            ));
                        }
                        full_text.push_str(&visible);
                        yield Ok::<Bytes, std::io::Error>(event(
                            "response.output_text.delta",
                            json!({
                                "type": "response.output_text.delta",
                                "item_id": message_item_id,
                                "output_index": text_index,
                                "content_index": 0,
                                "delta": visible,
                            }),
                        ));
                    }
                    if completed {
                        break;
                    }
                    last_event = Instant::now();
                }
                Err(e) => {
                    let message = format!("upstream stream error: {e}");
                    failed = Some(message.clone());
                    yield Ok::<Bytes, std::io::Error>(event(
                        "response.failed",
                        json!({
                            "type": "response.failed",
                            "response": response_with_request(
                                &response_id,
                                &model,
                                created,
                                "failed",
                                json!([]),
                                map_usage(usage.as_ref()),
                                requested_effort,
                                &request_fields,
                            ),
                            "error": {"code": "upstream_error", "message": message},
                        }),
                    ));
                    completed = true;
                    break;
                }
            }
        }

        if !completed {
            let (tail_text, tail_calls) = scanner.finish();
            recovered.extend(tail_calls);
            // A recovered tool call changes `stop` to `tool_calls`; `length`
            // and `max_tokens` are intentionally left alone.
            agg.recover_inband_tool_calls();
            let truncated = is_truncated(agg.finish_reason.as_deref());
            let response_status = if truncated { "incomplete" } else { "completed" };
            if !tail_text.is_empty() {
                if reasoning_started && !reasoning_done {
                    reasoning_done = true;
                    for e in reasoning_done_events(
                        &reasoning_item_id,
                        &reasoning_text,
                        response_status,
                    ) {
                        yield Ok::<Bytes, std::io::Error>(e);
                    }
                    output.push(reasoning_item(
                        &reasoning_item_id,
                        &reasoning_text,
                        response_status,
                    ));
                }
                if !text_started {
                    text_started = true;
                    text_index = output.len();
                    yield Ok::<Bytes, std::io::Error>(event(
                        "response.output_item.added",
                        json!({
                            "type": "response.output_item.added",
                            "output_index": text_index,
                            "item": message_item(&message_item_id, "", "in_progress"),
                        }),
                    ));
                    yield Ok(event(
                        "response.content_part.added",
                        json!({
                            "type": "response.content_part.added",
                            "item_id": message_item_id,
                            "output_index": text_index,
                            "content_index": 0,
                            "part": {"type": "output_text", "text": "", "annotations": []},
                        }),
                    ));
                }
                full_text.push_str(&tail_text);
                yield Ok::<Bytes, std::io::Error>(event(
                    "response.output_text.delta",
                    json!({
                        "type": "response.output_text.delta",
                        "item_id": message_item_id,
                        "output_index": text_index,
                        "content_index": 0,
                        "delta": tail_text,
                    }),
                ));
            }

            // Reasoning-only turn: no visible text ever arrived, so the item was
            // never closed above.
            if reasoning_started && !reasoning_done {
                let reasoning_status = if truncated { "incomplete" } else { "completed" };
                for e in reasoning_done_events(
                    &reasoning_item_id,
                    &reasoning_text,
                    reasoning_status,
                ) {
                    yield Ok::<Bytes, std::io::Error>(e);
                }
                output.push(reasoning_item(
                    &reasoning_item_id,
                    &reasoning_text,
                    reasoning_status,
                ));
            }

            if text_started {
                yield Ok::<Bytes, std::io::Error>(event(
                    "response.output_text.done",
                    json!({
                        "type": "response.output_text.done",
                        "item_id": message_item_id,
                        "output_index": text_index,
                        "content_index": 0,
                        "text": full_text,
                    }),
                ));
                let part = json!({"type": "output_text", "text": full_text, "annotations": []});
                yield Ok(event(
                    "response.content_part.done",
                    json!({
                        "type": "response.content_part.done",
                        "item_id": message_item_id,
                        "output_index": text_index,
                        "content_index": 0,
                        "part": part,
                    }),
                ));
                let item = message_item(&message_item_id, &full_text, response_status);
                yield Ok(event(
                    "response.output_item.done",
                    json!({
                        "type": "response.output_item.done",
                        "output_index": text_index,
                        "item": item,
                    }),
                ));
                output.push(item);
            }

            let mut calls = recover_calls(&recovered, &agg, &tool_ctx);
            for call in &mut calls {
                if call.is_custom() {
                    call.arguments = json!({"input": call.payload()}).to_string();
                }
            }
            let base_index = output.len();
            for (i, call) in calls.iter().enumerate() {
                let output_index = base_index + i;
                let item_id = format!("fc_{}", uuid::Uuid::new_v4().simple());
                let mut added = tool_item(&item_id, call, "in_progress");
                if let Some(obj) = added.as_object_mut() {
                    // Announce the call with an empty payload, then stream it.
                    if call.is_custom() {
                        obj.insert("input".into(), Value::String(String::new()));
                    } else {
                        obj.insert("arguments".into(), Value::String(String::new()));
                    }
                }
                yield Ok::<Bytes, std::io::Error>(event(
                    "response.output_item.added",
                    json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": added,
                    }),
                ));
                if call.is_custom() {
                    let payload = call.payload();
                    yield Ok(event(
                        "response.custom_tool_call_input.delta",
                        json!({
                            "type": "response.custom_tool_call_input.delta",
                            "item_id": item_id,
                            "output_index": output_index,
                            "delta": payload,
                        }),
                    ));
                    yield Ok(event(
                        "response.custom_tool_call_input.done",
                        json!({
                            "type": "response.custom_tool_call_input.done",
                            "item_id": item_id,
                            "output_index": output_index,
                            "input": payload,
                        }),
                    ));
                } else {
                    yield Ok(event(
                        "response.function_call_arguments.delta",
                        json!({
                            "type": "response.function_call_arguments.delta",
                            "item_id": item_id,
                            "output_index": output_index,
                            "delta": call.arguments,
                        }),
                    ));
                    yield Ok(event(
                        "response.function_call_arguments.done",
                        json!({
                            "type": "response.function_call_arguments.done",
                            "item_id": item_id,
                            "output_index": output_index,
                            "arguments": call.arguments,
                        }),
                    ));
                }
                let item = tool_item(&item_id, call, response_status);
                yield Ok(event(
                    "response.output_item.done",
                    json!({
                        "type": "response.output_item.done",
                        "output_index": output_index,
                        "item": item,
                    }),
                ));
                output.push(item);
            }

            if output.is_empty() {
                // Never complete with an empty output: some clients index
                // `output[0]` unconditionally.
                let item = message_item(&message_item_id, "", response_status);
                yield Ok::<Bytes, std::io::Error>(event(
                    "response.output_item.added",
                    json!({
                        "type": "response.output_item.added",
                        "output_index": 0,
                        "item": message_item(&message_item_id, "", "in_progress"),
                    }),
                ));
                yield Ok(event(
                    "response.output_item.done",
                    json!({
                        "type": "response.output_item.done",
                        "output_index": 0,
                        "item": item,
                    }),
                ));
                output.push(item);
            }

            let terminal_event = if truncated {
                "response.incomplete"
            } else {
                "response.completed"
            };
            let response_usage = if usage.is_some() {
                map_usage(usage.as_ref())
            } else {
                empty_usage
            };
            let mut response = response_with_request(
                &response_id,
                &model,
                created,
                response_status,
                Value::Array(output.clone()),
                response_usage,
                requested_effort,
                &request_fields,
            );
            if truncated {
                response["incomplete_details"] = json!({"reason": "max_output_tokens"});
            }
            yield Ok::<Bytes, std::io::Error>(event(
                terminal_event,
                json!({"type": terminal_event, "response": response}),
            ));

            let mut history = history_prefix;
            history.extend(assistant_messages(
                &reasoning_text,
                &full_text,
                &calls,
            ));
            save_history(&state.data_dir, response_id.clone(), history);
        }

        let latency = started.elapsed().as_millis() as u64;
        let metrics = crate::upstream::usage_metrics(usage.as_ref());
        state
            .record_request(RequestRecord {
                at: now_ms(),
                model: model.clone(),
                account_id,
                account_name,
                stream: true,
                ok: failed.is_none(),
                status: 200,
                latency_ms: latency,
                prompt_tokens: prompt_tokens(usage.as_ref()),
                completion_tokens: completion_tokens(usage.as_ref()),
                credit: metrics.credit,
                cache_hit_tokens: metrics.cache_hit_tokens,
                cache_miss_tokens: metrics.cache_miss_tokens,
                cache_write_tokens: metrics.cache_write_tokens,
                error: failed,
            })
            .await;
    };
    Body::from_stream(stream)
}

/// Merge the calls the upstream emitted structurally with the ones recovered
/// from in-band DSML markup, de-duplicated by (name, arguments) so a chatty turn
/// is never replayed twice. Each call gets a fresh id because clients echo it
/// back in `function_call_output`.
fn recover_calls(recovered: &[TextToolCall], agg: &ChatAggregate, ctx: &ToolCtx) -> Vec<Call> {
    let mut out: Vec<Call> = Vec::new();
    let mut seen: BTreeMap<(String, String), ()> = BTreeMap::new();
    let mut push = |name: String, arguments: String, out: &mut Vec<Call>| {
        if seen.insert((name.clone(), arguments.clone()), ()).is_none() {
            let resolved = resolve_call(ctx, &name);
            out.push(Call {
                id: format!("call_{}", uuid::Uuid::new_v4().simple()),
                chat_name: resolved
                    .map(|(key, _)| key.clone())
                    .unwrap_or_else(|| name.clone()),
                kind: resolved
                    .map(|(_, spec)| spec.kind)
                    .unwrap_or(ToolKind::Function),
                namespace: resolved.and_then(|(_, spec)| spec.namespace.clone()),
                name: resolved
                    .map(|(_, spec)| spec.name.clone())
                    .unwrap_or(name.clone()),
                arguments,
            });
        }
    };
    // Structured and recovered calls are de-duplicated by (name, arguments);
    // each call receives a fresh id so clients never replay the same call id.
    for call in calls_of(agg, ctx) {
        push(call.name, call.arguments, &mut out);
    }
    for call in recovered {
        push(call.name.clone(), call.arguments.to_string(), &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_data_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wb-responses-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn flattens_string_input_with_instructions() {
        let body = json!({
            "instructions": "be brief",
            "input": "hi",
            "max_output_tokens": 64,
            "temperature": 0.2,
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "hi");
    }

    #[test]
    fn continuation_nudge_sits_right_after_the_last_user_turn() {
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "fix the bug"}]},
                {"type": "function_call", "name": "shell", "arguments": "{}", "call_id": "call_1"},
                {"type": "function_call_output", "call_id": "call_1", "output": "ok"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "继续"}]},
            ],
            "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}],
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        let nudge_at = messages
            .iter()
            .position(|m| m.get("content").and_then(Value::as_str) == Some(CONTINUATION_NUDGE))
            .expect("nudge message missing");
        assert_eq!(messages[nudge_at]["role"], "system");
        assert_eq!(messages[nudge_at - 1]["content"], "继续");
        assert_eq!(messages.len(), 5);
    }

    #[test]
    fn no_nudge_without_tools() {
        let body = json!({
            "input": "hi",
            "tools": [],
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert!(!messages
            .iter()
            .any(|m| m.get("content").and_then(Value::as_str) == Some(CONTINUATION_NUDGE)));
    }

    #[test]
    fn converts_function_call_round_trip_into_tool_messages() {
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "list files"}]},
                {"type": "function_call", "name": "shell", "arguments": "{\"cmd\":\"ls\"}", "call_id": "call_1"},
                {"type": "function_call_output", "call_id": "call_1", "output": "a.txt"}
            ]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert_eq!(messages[0]["content"], "list files");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["tool_calls"][0]["function"]["name"], "shell");
        assert_eq!(messages[2]["role"], "tool");
        assert_eq!(messages[2]["tool_call_id"], "call_1");
        assert_eq!(messages[2]["content"], "a.txt");
        assert_eq!(messages.len(), 3);
    }

    #[test]
    fn relays_images_from_tool_output_as_a_following_user_message() {
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "look"}]},
                {"type": "function_call", "name": "view_image", "arguments": "{\"path\":\"/tmp/a.png\"}", "call_id": "call_img"},
                {"type": "function_call_output", "call_id": "call_img", "output": [
                    {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
                ]}
            ]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert_eq!(messages.len(), 4, "image must not be dropped: {messages:?}");
        assert_eq!(messages[2]["role"], "tool");
        assert_eq!(messages[2]["content"], "");
        assert_eq!(messages[3]["role"], "user");
        let parts = messages[3]["content"].as_array().expect("content parts");
        assert_eq!(parts[0]["type"], "text");
        assert!(parts[0]["text"].as_str().unwrap().contains("call_img"));
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,AAAA");
    }

    #[test]
    fn images_follow_all_parallel_tool_results() {
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "look"}]},
                {"type": "function_call", "name": "view_image", "arguments": "{\"path\":\"/tmp/a.png\"}", "call_id": "call_img"},
                {"type": "function_call", "name": "shell", "arguments": "{\"cmd\":\"ls\"}", "call_id": "call_sh"},
                {"type": "function_call_output", "call_id": "call_img", "output": [
                    {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
                ]},
                {"type": "function_call_output", "call_id": "call_sh", "output": "ok"},
            ]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        let roles: Vec<_> = messages
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(
            roles,
            vec!["user", "assistant", "tool", "tool", "user"],
            "images must come after every tool result: {messages:?}"
        );
        assert_eq!(messages[2]["tool_call_id"], "call_img");
        assert_eq!(messages[3]["tool_call_id"], "call_sh");
        let parts = messages[4]["content"].as_array().expect("content parts");
        assert!(parts[0]["text"].as_str().unwrap().contains("call_img"));
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,AAAA");
    }

    #[test]
    fn merges_parallel_function_calls_into_one_assistant_message() {
        let body = json!({
            "input": [
                {"type": "function_call", "name": "a", "arguments": "{}", "call_id": "c1"},
                {"type": "function_call", "name": "b", "arguments": "{}", "call_id": "c2"}
            ]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["tool_calls"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn replays_historical_reasoning_items_without_duplicate_text() {
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "fix"}]},
                {
                    "type": "reasoning",
                    "id": "rs_1",
                    "summary": [{"type": "summary_text", "text": "trace the call chain"}]
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "patched"}]
                },
                {
                    "type": "reasoning",
                    "id": "rs_2",
                    "summary": [{"type": "summary_text", "text": "trace the call chain"}]
                },
                {
                    "type": "function_call",
                    "name": "shell",
                    "arguments": "{}",
                    "call_id": "call_1"
                }
            ]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        let reasoning: Vec<_> = messages
            .iter()
            .filter_map(|m| m.get("reasoning_content").and_then(Value::as_str))
            .collect();
        assert_eq!(reasoning, vec!["trace the call chain"]);
        assert!(messages
            .iter()
            .any(|m| { m.get("content") == Some(&Value::String("patched".into())) }));
        assert!(messages.iter().any(|m| {
            m.get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| calls[0]["function"]["name"] == "shell")
        }));
    }

    #[test]
    fn continuation_nudge_survives_reasoning_replay() {
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "finish it"}]},
                {"type": "reasoning", "summary": [{"type": "summary_text", "text": "keep going"}]}
            ],
            "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert!(messages.iter().any(|m| {
            m.get("role").and_then(Value::as_str) == Some("system")
                && m.get("content").and_then(Value::as_str) == Some(CONTINUATION_NUDGE)
        }));
        assert!(messages
            .iter()
            .any(|m| m.get("reasoning_content").and_then(Value::as_str) == Some("keep going")));
    }

    #[test]
    fn converts_flat_tools_to_chat_shape() {
        let tools = json!([
            {"type": "function", "name": "shell", "description": "run", "parameters": {"type": "object"}},
            {"type": "local_shell"}
        ]);
        let ctx = convert_tools(&tools);
        assert_eq!(ctx.chat_tools.len(), 2);
        assert_eq!(ctx.chat_tools[0]["function"]["name"], "shell");
        assert_eq!(ctx.chat_tools[0]["type"], "function");
        assert_eq!(ctx.chat_tools[1]["function"]["name"], "local_shell");
        assert!(ctx
            .chat_to_spec
            .values()
            .all(|s| s.kind == ToolKind::Function));
    }

    #[test]
    fn wraps_custom_tools_as_single_string_functions() {
        let tools = json!([{
            "type": "custom",
            "name": "apply_patch",
            "description": "Edit files. This is a FREEFORM tool.",
            "format": {"type": "grammar", "syntax": "lark", "definition": "start: patch"}
        }]);
        let ctx = convert_tools(&tools);
        assert_eq!(ctx.chat_to_spec["apply_patch"].kind, ToolKind::Custom);
        assert_eq!(ctx.chat_tools.len(), 1);
        assert_eq!(ctx.chat_tools[0]["type"], "function");
        assert_eq!(ctx.chat_tools[0]["function"]["name"], "apply_patch");
        assert_eq!(
            ctx.chat_tools[0]["function"]["parameters"]["required"][0],
            "input"
        );
        let description = ctx.chat_tools[0]["function"]["description"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(description.contains("lark"), "{description}");
    }

    #[test]
    fn namespaces_flatten_and_restore_original_tool_names() {
        let tools = json!([{
            "type": "namespace",
            "name": "mcp__docs",
            "tools": [
                {"type": "function", "name": "search", "parameters": {"type": "object"}},
                {
                    "type": "function",
                    "name": "a_very_long_tool_name_that_will_cross_the_sixty_four_character_limit",
                    "parameters": {"type": "object"}
                }
            ]
        }]);
        let ctx = convert_tools(&tools);
        assert_eq!(ctx.chat_tools.len(), 2);
        let flat = ctx.chat_tools[0]["function"]["name"].as_str().unwrap();
        assert_eq!(flat, "mcp__docs__search");
        assert!(
            ctx.chat_tools[1]["function"]["name"]
                .as_str()
                .unwrap()
                .len()
                <= 64
        );

        let agg = ChatAggregate::default();
        let calls = calls_of(&agg, &ctx);
        assert!(calls.is_empty());

        let mut agg = ChatAggregate::default();
        agg.tool_calls.insert(
            0,
            crate::api::openai::ToolCallAcc {
                id: Some("call_ns".into()),
                name: flat.into(),
                arguments: "{}".into(),
            },
        );
        let calls = calls_of(&agg, &ctx);
        assert_eq!(calls[0].name, "search");
        assert_eq!(calls[0].namespace.as_deref(), Some("mcp__docs"));
        let items = output_items("", "", &calls, "completed");
        assert_eq!(items[0]["name"], "search");
        assert_eq!(items[0]["namespace"], "mcp__docs");
    }

    #[test]
    fn tool_choice_is_mapped_to_the_namespaced_chat_name() {
        let tools = json!([{
            "type": "namespace",
            "name": "mcp__docs",
            "tools": [{"type": "function", "name": "search", "parameters": {"type": "object"}}]
        }]);
        let ctx = convert_tools(&tools);
        let choice =
            convert_tool_choice(&json!({"type": "function", "name": "search"}), &ctx).unwrap();
        assert_eq!(choice["function"]["name"], "mcp__docs__search");
        assert!(convert_tool_choice(&json!({"type": "function"}), &ctx).is_none());
    }

    #[test]
    fn tool_choice_to_a_filtered_tool_is_dropped() {
        let tools = convert_tools(&json!([{
            "type": "function",
            "name": "shell",
            "parameters": {"type": "object"}
        }]));
        let choice = convert_tool_choice(
            &json!({"type": "function", "name": "not_available"}),
            &tools,
        )
        .unwrap();
        assert!(!tool_choice_targets_available(&choice, &tools.chat_tools));
        let valid =
            convert_tool_choice(&json!({"type": "function", "name": "shell"}), &tools).unwrap();
        assert!(tool_choice_targets_available(&valid, &tools.chat_tools));
    }

    #[test]
    fn o_series_models_use_max_completion_tokens() {
        for model in ["o1", "o3-mini", "o4-mini", "openai/o3", "gpt-5"] {
            assert!(uses_max_completion_tokens(model), "{model}");
        }
        for model in ["auto", "glm-5.3", "deepseek-v4.1-flash"] {
            assert!(!uses_max_completion_tokens(model), "{model}");
        }
    }

    #[test]
    fn images_are_degraded_for_text_only_models() {
        let catalogue = vec![json!({
            "id": "text-only",
            "supportsImages": false
        })];
        assert!(!model_supports_images_from_catalogue(
            &catalogue,
            "text-only"
        ));
        assert!(model_supports_images_from_catalogue(
            &catalogue,
            "unknown-model"
        ));
        let body = degrade_images(json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "describe"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
                ]
            }]
        }));
        let parts = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts[0]["text"], "describe");
        assert_eq!(parts[1]["type"], "text");
        assert!(parts[1]["text"]
            .as_str()
            .unwrap()
            .contains("does not support image input"));
    }

    #[test]
    fn truncation_maps_to_incomplete_response_and_event() {
        assert_eq!(
            output_items("", "half", &[], "incomplete")[0]["status"],
            "incomplete"
        );
        assert!(is_truncated(Some("length")));
        assert!(is_truncated(Some("max_tokens")));
        assert!(!is_truncated(Some("stop")));
        let response = base_response(
            "resp_cut",
            "auto",
            0,
            "incomplete",
            json!([]),
            Value::Null,
            None,
        );
        let mut response = response;
        if is_truncated(Some("length")) {
            response["incomplete_details"] = json!({"reason": "max_output_tokens"});
        }
        assert_eq!(response["status"], "incomplete");
        assert_eq!(
            response["incomplete_details"]["reason"],
            "max_output_tokens"
        );
    }

    #[test]
    fn sse_terminals_and_in_progress_frames_are_protocol_shaped() {
        let frames = [
            (
                "response.completed",
                json!({"type": "response.completed", "response": {
                    "status": "completed",
                    "output": [{"type": "message", "status": "completed"}]
                }}),
            ),
            (
                "response.incomplete",
                json!({
                    "type": "response.incomplete",
                    "response": {
                        "status": "incomplete",
                        "incomplete_details": {"reason": "max_output_tokens"},
                        "output": [{"type": "message", "status": "incomplete"}]
                    }
                }),
            ),
            (
                "response.in_progress",
                json!({"type": "response.in_progress", "response": {"status": "in_progress"}}),
            ),
        ];
        let body: String = frames
            .iter()
            .map(|(name, data)| sse_event(name, &data.to_string()))
            .collect();
        let parsed = sse_payloads(&body);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].0, "response.completed");
        assert_eq!(parsed[1].0, "response.incomplete");
        assert_eq!(
            parsed[1].1["response"]["incomplete_details"]["reason"],
            "max_output_tokens"
        );
        assert_eq!(parsed[2].1["response"]["status"], "in_progress");
    }

    #[test]
    fn response_history_survives_a_new_store_instance() {
        let dir = test_data_dir();
        let id = "resp_persistent".to_string();
        save_history(
            &dir,
            id.clone(),
            vec![json!({"role": "user", "content": "remember me"})],
        );
        let reopened = ResponseStore::open(&dir).expect("reopen sqlite store");
        let loaded = reopened.load(&id).expect("stored history");
        assert_eq!(loaded[0]["content"], "remember me");
        assert!(dir.join(RESPONSE_STORE_FILE).exists());
    }

    #[test]
    fn previous_history_accepts_both_input_and_instructions() {
        let dir = test_data_dir();
        let id = "resp_with_prev".to_string();
        save_history(
            &dir,
            id.clone(),
            vec![json!({"role": "user", "content": "first"})],
        );
        let body = json!({
            "instructions": "be concise",
            "previous_response_id": id,
            "input": "second"
        });
        let history = load_history(&dir, &id);
        let messages = build_messages(body.as_object().unwrap(), Some(&id), history).unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "first");
        assert_eq!(messages[2]["content"], "second");
    }

    #[test]
    fn empty_tool_list_omits_tools_and_choice_handling() {
        let ctx = convert_tools(&json!([]));
        assert!(ctx.chat_tools.is_empty());
        assert!(convert_tool_choice(&json!("required"), &ctx).is_some());
    }

    #[test]
    fn reasoning_effort_reaches_the_chat_upstream() {
        for (raw, expected) in [
            ("high", Some("high")),
            ("MAX", Some("max")),
            (" low ", Some("low")),
            ("auto", None),
            ("none", None),
            ("bogus", None),
        ] {
            let body = json!({"reasoning": {"effort": raw}});
            assert_eq!(
                reasoning_effort(body.as_object().unwrap()),
                expected,
                "effort {raw:?}"
            );
        }
        let no_reasoning = json!({});
        assert_eq!(reasoning_effort(no_reasoning.as_object().unwrap()), None);
    }

    #[test]
    fn response_envelope_echoes_the_requested_effort() {
        let body = base_response(
            "resp_x",
            "deepseek-v4.1-flash",
            0,
            "completed",
            json!([]),
            Value::Null,
            Some("high"),
        );
        assert_eq!(body["reasoning"]["effort"], "high");

        let none = base_response(
            "resp_y",
            "deepseek-v4.1-flash",
            0,
            "completed",
            json!([]),
            Value::Null,
            None,
        );
        assert!(none["reasoning"]["effort"].is_null());
    }

    #[test]
    fn reasoning_becomes_the_first_output_item_without_encrypted_content() {
        let items = output_items("先看调用链", "改好了", &[], "completed");
        let array = items.as_array().unwrap();
        assert_eq!(array[0]["type"], "reasoning");
        assert_eq!(array[0]["summary"][0]["type"], "summary_text");
        assert_eq!(array[0]["summary"][0]["text"], "先看调用链");
        // Absent, not empty: an opaque blob we cannot decrypt would be echoed
        // back on the next turn and silently dropped.
        assert!(array[0].get("encrypted_content").is_none());
        assert_eq!(array[1]["type"], "message");
    }

    #[test]
    fn reasoning_item_is_skipped_when_the_upstream_sent_none() {
        let items = output_items("", "只有正文", &[], "completed");
        let array = items.as_array().unwrap();
        assert_eq!(array.len(), 1);
        assert_eq!(array[0]["type"], "message");
    }

    #[test]
    fn maps_custom_calls_back_to_custom_tool_call_items() {
        let calls = vec![Call {
            id: "call_1".into(),
            chat_name: "apply_patch".into(),
            name: "apply_patch".into(),
            arguments: json!({"input": "*** Begin Patch\n*** End Patch"}).to_string(),
            kind: ToolKind::Custom,
            namespace: None,
        }];
        let items = output_items("", "", &calls, "completed");
        let array = items.as_array().unwrap();
        assert_eq!(array[0]["type"], "custom_tool_call");
        assert_eq!(array[0]["input"], "*** Begin Patch\n*** End Patch");
        assert_eq!(array[0]["call_id"], "call_1");
        assert!(array[0].get("arguments").is_none());
    }

    #[test]
    fn custom_call_without_wrapper_still_yields_raw_payload() {
        let call = Call {
            id: "c".into(),
            chat_name: "apply_patch".into(),
            name: "apply_patch".into(),
            arguments: "*** Begin Patch".into(),
            kind: ToolKind::Custom,
            namespace: None,
        };
        assert_eq!(call.payload(), "*** Begin Patch");
    }

    #[test]
    fn replays_custom_tool_call_history_as_function_arguments() {
        let body = json!({
            "input": [
                {"type": "custom_tool_call", "name": "apply_patch", "input": "*** Begin Patch", "call_id": "c1"}
            ],
            "tools": [{"type": "custom", "name": "apply_patch"}]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert_eq!(
            messages[0]["tool_calls"][0]["function"]["name"],
            "apply_patch"
        );
        let args = messages[0]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(args).unwrap()["input"],
            "*** Begin Patch"
        );
    }

    #[test]
    fn namespaced_history_calls_use_the_flattened_chat_name() {
        let body = json!({
            "input": [
                {"type": "function_call", "name": "search", "namespace": "mcp__docs", "arguments": "{}", "call_id": "c1"}
            ],
            "tools": [{
                "type": "namespace",
                "name": "mcp__docs",
                "tools": [{"type": "function", "name": "search", "parameters": {"type": "object"}}]
            }]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert_eq!(
            messages[0]["tool_calls"][0]["function"]["name"],
            "mcp__docs__search"
        );
    }

    #[test]
    fn custom_namespaced_tool_round_trips_with_namespace() {
        let body = json!({
            "input": [
                {"type": "custom_tool_call", "name": "apply_patch", "namespace": "workspace", "input": "*** Begin Patch", "call_id": "c1"}
            ],
            "tools": [{
                "type": "namespace",
                "name": "workspace",
                "tools": [{"type": "custom", "name": "apply_patch"}]
            }]
        });
        let messages = build_messages(body.as_object().unwrap(), None, None).unwrap();
        assert_eq!(
            messages[0]["tool_calls"][0]["function"]["name"],
            "workspace__apply_patch"
        );
        let args = messages[0]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(args).unwrap()["input"],
            "*** Begin Patch"
        );
    }

    #[test]
    fn maps_usage_details() {
        let usage = json!({
            "prompt_tokens": 10,
            "completion_tokens": 4,
            "prompt_tokens_details": {"cached_tokens": 3},
            "completion_tokens_details": {"reasoning_tokens": 2}
        });
        let mapped = map_usage(Some(&usage));
        assert_eq!(mapped["input_tokens"], 10);
        assert_eq!(mapped["output_tokens"], 4);
        assert_eq!(mapped["total_tokens"], 14);
        assert_eq!(mapped["input_tokens_details"]["cached_tokens"], 3);
        assert_eq!(mapped["output_tokens_details"]["reasoning_tokens"], 2);
    }

    #[test]
    fn builds_text_and_function_call_items() {
        let calls = vec![Call {
            id: "call_1".into(),
            chat_name: "shell".into(),
            name: "shell".into(),
            arguments: "{}".into(),
            kind: ToolKind::Function,
            namespace: None,
        }];
        let items = output_items("", "hello", &calls, "completed");
        let array = items.as_array().unwrap();
        assert_eq!(array.len(), 2);
        assert_eq!(array[0]["type"], "message");
        assert_eq!(array[0]["content"][0]["text"], "hello");
        assert_eq!(array[1]["type"], "function_call");
        assert_eq!(array[1]["call_id"], "call_1");
    }

    #[test]
    fn empty_output_still_has_one_item() {
        let items = output_items("", "", &[], "completed");
        assert_eq!(items.as_array().unwrap().len(), 1);
    }

    #[test]
    fn replays_previous_response_history() {
        let id = "resp_test_history".to_string();
        let dir = test_data_dir();
        save_history(
            &dir,
            id.clone(),
            vec![json!({"role": "user", "content": "first"})],
        );
        let body = json!({"input": "second"});
        let history = load_history(&dir, &id);
        let messages = build_messages(body.as_object().unwrap(), Some(&id), history).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["content"], "first");
        assert_eq!(messages[1]["content"], "second");
    }

    #[test]
    fn full_input_with_previous_id_is_not_duplicated() {
        let id = "resp_test_no_dup".to_string();
        let dir = test_data_dir();
        save_history(
            &dir,
            id.clone(),
            vec![
                json!({"role": "user", "content": "first"}),
                json!({"role": "assistant", "content": "answer"}),
            ],
        );
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "first"}]},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "answer"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "second"}]}
            ]
        });
        let history = load_history(&dir, &id);
        let messages = build_messages(body.as_object().unwrap(), Some(&id), history).unwrap();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert_eq!(messages[2]["content"], "second");
    }

    #[test]
    fn sliding_window_input_with_previous_id_does_not_repeat_turns() {
        let id = "resp_test_window".to_string();
        let dir = test_data_dir();
        save_history(
            &dir,
            id.clone(),
            vec![
                json!({"role": "user", "content": "first"}),
                json!({"role": "assistant", "content": "answer"}),
                json!({"role": "user", "content": "second"}),
            ],
        );
        let body = json!({
            "input": [
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "answer"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "second"}]}
            ]
        });
        let history = load_history(&dir, &id);
        let messages = build_messages(body.as_object().unwrap(), Some(&id), history).unwrap();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert_eq!(messages[0]["content"], "first");
        assert_eq!(messages[1]["content"], "answer");
        assert_eq!(messages[2]["content"], "second");
    }

    #[test]
    fn full_input_with_instructions_and_previous_id_is_not_duplicated() {
        let id = "resp_test_no_dup_sys".to_string();
        let dir = test_data_dir();
        save_history(
            &dir,
            id.clone(),
            vec![json!({"role": "user", "content": "task"})],
        );
        let body = json!({
            "instructions": "sys",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "task"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "next"}]}
            ]
        });
        let history = load_history(&dir, &id);
        let messages = build_messages(body.as_object().unwrap(), Some(&id), history).unwrap();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "task");
        assert_eq!(messages[2]["content"], "next");
    }

    #[test]
    fn keeps_system_prompt_ahead_of_replayed_history() {
        let id = "resp_test_history_sys".to_string();
        let dir = test_data_dir();
        save_history(
            &dir,
            id.clone(),
            vec![json!({"role": "user", "content": "first"})],
        );
        let body = json!({"instructions": "sys", "input": "second"});
        let history = load_history(&dir, &id);
        let messages = build_messages(body.as_object().unwrap(), Some(&id), history).unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "first");
        assert_eq!(messages[2]["content"], "second");
    }
}
