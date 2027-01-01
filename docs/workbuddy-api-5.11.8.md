# WorkBuddy 5.11.8 上游 API 调查报告

> 调查对象：`/home/lsyes/WorkBuddy5.11.8`（WorkBuddy Desktop 5.11.8，Linux 解包目录）。
> 调查方法：对 `resources/app_extracted/{main,cli,renderer}` 做静态分析，逐条追到实际构造请求的代码位置；**未向线上发出任何请求**，文中“字段/响应形态”均来自客户端代码，标注“推断”的仅限于代码未直接体现的部分。
> 文档目的：给 `workbuddy-proxy` 的维护者一份 5.11.8 上游接口速查表，并指出代理当前已接/未接的差距。

---

## 0. 一页速览

WorkBuddy 5.11.8 仍然只有一个推理入口 **`POST /v2/chat/completions`**（流式 Chat Completions）。围绕它新增/明确的一圈“卫星接口”才是本版的变化：

| 能力 | 方法 | 路径 | 调用方 |
| --- | --- | --- | --- |
| 对话（流式 Chat Completions） | POST | `/v2/chat/completions` | 桌面端、CLI、VLM 代理 |
| 容量队列查询 | POST | `/v2/chat/queue/status` | 桌面端 |
| 取消排队 | POST | `/v2/chat/queue/cancel` | 桌面端 |
| 本轮额度预估 | POST | `/v2/chat/prediction` | 桌面端 |
| 模型繁忙度 | POST | `/v2/chat/busy` | 渲染进程 |
| 结构化判断（judge） | POST | `/v2/chat/decisions` | CLI |
| 远端产品配置 | GET | `/v3/config` | 桌面端 / CLI |
| 实验/产品配置覆盖 | POST | `/v2/feature-flag/api/product-config` | 桌面端 |
| 特性开关检查 | GET | `/v2/feature-flag/api/feature-flags/check` | 桌面端 |
| 个人模型目录 | GET | `/v2/enterprises/personal/models` | 桌面端 / CLI |
| 临时 API key | POST | `/v2/api-keys` | 桌面端（云服务连接工具） |
| 旧临时 key | POST | `/agenttool/v1/tempkey` | 桌面端 |
| 登录/续期 | POST/GET | `/v2/plugin/auth/*`、`/v2/auth/token/refresh` | 桌面端 / 代理 |
| 计费、签到、积分 | POST | `/v2/billing/meter/*` | 桌面端 / CLI |
| 地理封锁探测 | GET | `/v2/geoblock` | 桌面端 / CLI |

三个对代理最值得注意的结论：

1. **请求头又加了一批字段**：`X-Agent-Purpose`、`X-Agent-Runtime`、`X-Compaction`、`X-Context-Compacted`、`X-Root-Request-ID`、`X-Parent-Conversation-ID`，以及 `traceparent` / `b3` / `X-B3-*` / `X-Trace-ID`。它们描述“这次请求是谁、属于哪条会话的哪一步”，不是随便塞的噪声。
2. **请求体多了 3 个非标准字段**：`cache_retention`（`short`/`long`）、`reasoning_summary`、`extra_vars`（`growthEvent`、`initiator`）；`stream_options` 为标准字段但桌面端/CLI 会用；响应 `usage` 里多了 `credit` 与 `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens` / `prompt_cache_write_tokens`。
3. **容量排队不再伪装成普通 429**：上游会用业务错误码 `6020/6021/6022` 明确区分“排队中/队列满/用户并发超限”，并给出 `retry_after`、`queue_position` 等字段，可查可取消。

---

## 1. 端点前缀与基础约定

- `cli/product.json` 里 `endpoint = https://www.workbuddy.cn`、`stagingEndpoint = https://staging.workbuddy.cn`；运行时实际 API 基址是 `https://copilot.tencent.com`（代理默认值，也是日志里推理请求的 host）。
- 备选/海外（`officialEndpoints`）：`https://www.workbuddy.cn`、`https://staging.workbuddy.cn`、`https://wb.tencentbuddy.com`、`https://copilot.tencent.com`、`https://staging-copilot.tencent.com`、`https://www.codebuddy.ai`、`https://staging-codebuddy.tencent.com`。
- 登录页域名：`https://www.workbuddy.cn`（海外 `https://www.workbuddy.ai`）。
- 统一响应形状大体是 `{ "code": 0, "msg": "...", "data": ... }`；`code !== 0` 为业务错误，`requestId` 用于排障。
- 除登录轮询等少数显式 `X-No-Authorization: true`（且同时 `X-No-User-Id` / `X-No-Enterprise-Id` / `X-No-Department-Info`）的请求外，均带 `Authorization: Bearer <accessToken>`。

### 1.1 通用请求头

来自 CLI 的常量定义（`cli/dist/codebuddy-lite-wb.mjs`，模块 `63355`）与桌面端 `applyGatewayHeaders`：

| Header | 取值/含义 |
| --- | --- |
| `Authorization` | `Bearer <accessToken>` |
| `X-User-Id` | 账号 UID（企业账号必带） |
| `X-Enterprise-Id` / `X-Tenant-Id` | 企业 ID，二者同值 |
| `X-Domain` | 登录态里的 `domain` |
| `X-Product` | `deploymentType`，默认 `SaaS`（`main/common.js` 网关拦截器；VLM 网关同；仅个别市场页硬编码 `WorkBuddy`） |
| `X-IDE-Type` / `X-IDE-Name` | `WorkBuddy` |
| `X-IDE-Version` | 桌面端版本；`X-Product-Version` 同类 |
| `X-Agent-Intent` | `craft`（另有 `ask`/`plan` 等模式值） |
| `X-Agent-Runtime` | `local-agent` \| `cloud-agent` \| `agent-agent` |
| `X-Agent-Type` | `main` / `subagent` 等（压缩调用为 `compaction`） |
| `X-Agent-Purpose` | `conversation`、`subagent:<name>`、`compaction` 等 |
| `X-Model-ID` | 实际模型 id（如 `deepseek-v4.1-flash`） |
| `X-API-Key` | 请求级 API key；普通账号登录时可不带 |
| `X-Product-Version` / `X-Client-Version` / `X-Client-Platform` / `X-Client-Product` | 客户端标识 |
| `X-Private-Data` | `true`（桌面端/VLM 默认） |
| `X-Data-Tag` | 客户端数据分级标签 |
| `X-Conversation-ID` | 会话 id |
| `X-Conversation-Request-ID` | 一轮请求 id |
| `X-Conversation-Message-ID` | 单条消息 id |
| `X-Request-ID` | 请求 id，通常与 message id 相同 |
| `X-Root-Request-ID` | 根请求 id（续跑/子请求链） |
| `X-Parent-Conversation-ID` | 父会话 id（子代理/分支） |
| `X-Session-ID` | 部分接口使用 |
| `X-Compaction` | 压缩类型（`auto`/`manual`/`emergency` 等） |
| `X-Context-Compacted` | 上下文是否已被压缩 |
| `X-CodeBuddy-Request` | `1`（桌面端） |
| `x-requested-with` | `XMLHttpRequest` |
| `traceparent` / `b3` / `X-B3-TraceId` / `X-B3-SpanId` / `X-B3-ParentSpanId` / `X-B3-Sampled` / `X-Trace-ID` | W3C + B3 链路追踪 |
| `acp-connection-id` | VLM 代理侧连接 id |

> 代理现状：`src/upstream.rs` 的 `chat()` 已发送桌面端 5.11.8 的完整请求头：`X-User-Id`、`X-Enterprise-Id`/`X-Tenant-Id`、`X-Domain`、`X-Product=SaaS`、`X-Agent-Intent=craft`、`X-Agent-Type=main`、`X-Agent-Purpose=conversation`、`X-Agent-Runtime=local-agent`、`X-Private-Data=true`、`X-CodeBuddy-Request=1`、`X-Product-Version`/`X-Client-Version`/`X-Client-Platform`/`X-Client-Product`、`X-IDE-*`、`X-Conversation-*`，以及每次请求生成的 `traceparent` / `b3` / `X-B3-*` / `X-Trace-ID`。`X-Root-Request-ID`、`X-Parent-Conversation-ID`、`X-Compaction`、`X-Context-Compacted` 只在客户端显式传入时透传（压缩、子代理、续跑场景），普通请求不伪造。UA 默认值与 5.11.8 桌面端一致：`WorkBuddy/5.11.8 WorkBuddy/5.11.8 CLI/2.176.0`（`src/config.rs`）。

### 1.2 登录/鉴权相关端点（与 5.11.8 对齐）

`prefixPath` 来自产品配置 `authentication.attributes.prefixPath = "/plugin"`。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/v2/plugin/auth/state?platform=workbuddy` | 创建登录态，返回 `state` + `authUrl`（不含授权头） |
| GET | `/v2/plugin/auth/token?state=…` | 轮询登录结果；`11217` 表示尚未完成 |
| GET | `/v2/plugin/login/account?state=…` | 用刚拿到的 access token 取账号；`12151` 表示尚未完成 |
| GET | `/v2/plugin/accounts` | 账号快照（`accounts` / `allAccounts`） |
| POST | `/v2/plugin/auth/token/refresh` | 刷新令牌，`X-Refresh-Token` + `X-Auth-Refresh-Source: plugin` |
| POST | `/v2/plugin/auth/logout` | 吊销服务端会话（`X-Refresh-Token`，无 `Authorization`） |
| POST | `/v2/plugin/login/enterprise` / `/v2/plugin/login/enterprise/{enterpriseId}` | 切换个人/企业账号 |
| GET | `/v2/plugin/auth/handoff/info?code=…` | Web→桌面 handoff，先查身份（`uid`） |
| POST | `/v2/plugin/auth/handoff/token` | handoff 换取令牌，body `{code}` |
| POST | `/v2/plugin/device/auth/code` | 浏览器一次性登录码，返回 `deviceCode` / `expiresIn` |
| — | `/console/client-login?code=<deviceCode>&target=<target>` | 用一次性码打开的网页登录地址 |
| POST | `/v2/auth/token/refresh` | 旧版（非 `/plugin` 前缀）刷新，body 空，`X-Refresh-Token` |
| POST | `/v2/auth/token/wxide?tmpCode=<code>` | 微信 IDE 登录换 token |
| POST | `/v2/chat/prediction` | 见 §2.4.3 |

> 代理现状：已接 `/v2/plugin/auth/state`、`/v2/plugin/auth/token`、`/v2/plugin/accounts`、`/v2/plugin/auth/token/refresh`、手机号 SMS 登录，以及 5.11.8 新增的 `logout`（`POST /admin/api/accounts/{id}/logout`）和 `device/auth/code`（`POST /admin/api/login/device?target=/`，返回 `/console/client-login` 链接）；`handoff/info`、`handoff/token`、`login/enterprise`、`/v2/auth/token/refresh`（legacy）仍未接。

---

## 2. 对话端点 `POST /v2/chat/completions`

### 2.1 请求体

标准 Chat Completions 字段之外，桌面端/CLI 会补：

| 字段 | 取值 | 说明 |
| --- | --- | --- |
| `model` | 模型目录里的 id | 例如 `deepseek-v4.1-flash` |
| `messages[]` | 标准消息数组 | 角色含 `system`/`user`/`assistant`/`tool`；`developer` 会被代理折叠成 `system` |
| `stream` | 客户端按需 | 上游实际恒以流式返回；桌面端默认流式 |
| `stream_options` | `{ "include_usage": true }` | CLI 读取该开关；用于在末尾帧拿 usage |
| `reasoning_effort` | `minimal`/`low`/`medium`/`high`/`xhigh`/`max` | CLI 会归一化，未知值不转发；`none` 表示关闭思考 |
| `reasoning_summary` | `auto` | CLI 在启用思考或带 `reasoning_effort` 时自动注入 |
| `cache_retention` | `short` \| `long` | CLI 默认 `long`；`CODEBUDDY_DISABLE_PROMPT_CACHING_1H` 时 `short` |
| `temperature` / `top_p` / `max_tokens` / `max_completion_tokens` | 标准 | 原样透传 |
| `tools[]` / `tool_choice` | 标准 | 工具定义 |
| `extra_vars` | `{ "growthEvent": "...", "initiator": "user"\|"agent" }` | 桌面端/CLI 的运行时附加信息；`initiator` 由最后一条 user 消息的标记推断 |
| `store` / `text.verbosity` 等 | 标准 Responses 字段 | 仅在模型配置 `api` 指向 OpenAI Responses 时出现（自定义模型），WorkBuddy 自营网关不用 |

> 代理现状：`src/sanitize.rs` 的 `apply_chat_defaults()` 在三条协议路由（OpenAI / Anthropic / Responses）都会补齐 5.11.8 客户端字段：`cache_retention=long`（除非调用方给了 `short`）、模型支持 reasoning 或带 `reasoning_effort` 时 `reasoning_summary=auto`、`extra_vars.initiator`（按最后一条消息推断 `user`/`agent`）；`reasoning_effort` 会归一化，未知值丢弃而不是转发。同一文件还会把历史思考归一化成单份 `reasoning_content` 并去掉空/重复副本；`stream_options` 仍主动删除（上游不接受，usage 由终帧自带）。

### 2.2 流式响应与 usage

- 仍是标准 SSE chat 流：`data: {choices:[{delta:{...}}]}`，最后 `data: [DONE]`。
- `delta` 中可能同时出现：
  - `content`：可见文本；
  - `reasoning_content`：思维链（Anthropic 适配层会将其转换为 `thinking` / `thinking_delta`）；
  - `tool_calls[]`：结构化工具调用（也可能以 DSML 文本藏在 `content` 里，由客户端/代理回收）。
- 终帧 `usage` 新增（CLI 的 `readUsage` 与 usage 观测读取）：

| 字段 | 说明 |
| --- | --- |
| `prompt_tokens` / `completion_tokens` / `total_tokens` | 原有 |
| `credit` | 本轮消耗的额度（正数），CLI 用于费用统计 |
| `prompt_cache_hit_tokens` | 命中提示缓存的 token |
| `prompt_cache_miss_tokens` | 未命中（新写入）的 token |
| `prompt_cache_write_tokens` | 写入缓存的 token |
| `inputTokensDetails` / `prompt_tokens_details.cached_tokens` | 某些链路下替代缓存字段 |

> 代理：`openai.rs` 的 `ChatAggregate` 原样保存 `usage` 并在终帧转发（`usage_frame`），因此 `credit` / 缓存字段会随 usage 透传；`upstream::usage_metrics()` 同时从 `usage` 中提取 `credit` 与缓存 token，写入 `RequestRecord`，可在管理台「调用日志」详情里看到「消耗额度」与「缓存 Token（命中/未命中/写入）」。

### 2.3 容量队列错误（新增语义）

当模型容量不足，聊天请求会返回业务错误码（HTTP 2xx 或 4xx 由网关决定，客户端按 `code` 识别）：

| code | 含义 | 附带字段 |
| --- | --- | --- |
| `6020` | 排队等待中 | `model`、`conversation_request_id`、`queue_position`、`queue_size`、`estimated_wait`、`retry_after`、`client_user_type` |
| `6021` | 队列已满 | `queue_size` |
| `6022` | 用户并发/配额超限 | — |

客户端处理逻辑（`main/conversations.js`）：
- 收到 6020 后进入 `waiting`，按 `retry_after`（秒或毫秒，<1000 视为秒）调度轮询；
- 收到 6021 标记 `full`，6022 标记 `user_limit`；
- `retry_after` 缺省按 5s；轮询间隔按 `queue_position` 分档（≤10 → 2s，≤50 → 5s，否则 10s）；
- 事件流里若出现 `&& ErrorCode6020 &&` 之类文本模拟标记，桌面端也能识别为队列状态（自动化/回放场景）。

### 2.4 四个“外围”聊天接口

#### 2.4.1 队列状态 `POST /v2/chat/queue/status`

- 请求：`{ "model": "<id>" }`
- 头：`Authorization`、`Content-Type: application/json`、`X-Conversation-Request-ID`、可选 `X-Conversation-ID`；超时 15s。
- 响应：`{ "code": 0, "data": { "status": "waiting"|"ready"|"expired", "queue_position": n, "queue_size": n, "estimated_wait": n, "retry_after": n, "client_user_type": "...", "message": "..." } }`
- `data` 缺失时客户端视为 `expired`。

取消：`POST /v2/chat/queue/cancel`，body 同为 `{model}`，头同上（无 `X-Conversation-ID` 也可）。

> 代理现状：`upstream::parse_queue_error()` 识别 `6020/6021/6022`（顶层 `code` 或 `error.code`，队列字段兼容 `data` 与 `data.data` 两种包裹），把 `retry_after` 归一成秒（<1000 视为秒，否则毫秒）。聊天路由遇到它们时**不会**给账号冷却/换号：直接返回 HTTP 429 + `Retry-After`，OpenAI 错误体带 `error.code`、`error.retry_after`、`error.data`，SSE 流中的队列帧会转成 `rate_limit_error` 帧；Anthropic 与 Responses 适配层同样映射。队列查询/取消已通过 `/v1/workbuddy/queue/status`、`/v1/workbuddy/queue/cancel` 暴露（见 §2.4.1 与 §8）。

#### 2.4.2 模型繁忙度 `POST /v2/chat/busy`

- 请求：`{ "models": ["id", ...] }`（渲染进程每 50 个 id 一批，超时 5s）
- 响应：`{ "code": 0, "data": [ { "model": "id", "busy_level": "idle"|"normal"|"busy"|"congested"|"unavailable"|"unknown" } ] }`
- 客户端缓存约 50s，`unknown` 回退为旧值/`unavailable` 过期清理。

> 代理现状：已接。`POST /v1/workbuddy/chat/busy`，body `{models:[...]}`，返回上游 `data` 数组（`[{model,busy_level}]`）。

#### 2.4.3 本轮额度预估 `POST /v2/chat/prediction`

- 头：`Authorization`、`X-User-Id`、`X-Enterprise-Id`、`X-Tenant-Id`、`X-Domain`、`X-Conversation-ID`、`X-Conversation-Request-ID`、`X-Conversation-Message-ID`。
- 请求体：

```json
{
  "prediction_type": "credit_usage",
  "context": {
    "repo_path": "/path/to/repo",
    "user_raw_query": "用户输入（截断到 1000 字符）",
    "first_round": {
      "credit_usage": 12.34,
      "n_tool_calls": 3,
      "tool_names": ["read_file", "grep"],
      "prompt_tokens": 12000,
      "completion_tokens": 800,
      "cache_hit_tokens": 9000,
      "cache_write_tokens": 2000
    }
  }
}
```

- 响应：`{ "code": 0, "data": { "predicted_total_credit": { "min": 1.2, "max": 3.4 } } }`
- 校验：`min`/`max` 非负且 `min <= max`；`credit_usage === 0` 时不请求，直接认为 0；`n_tool_calls === 0` 时也不请求。
- 仅在首轮出现 usage 后触发一次；同一 `conversationRequestId` 不重复预测。

> 代理现状：已接。`POST /v1/workbuddy/chat/prediction` 把请求体原样转发给上游 `/v2/chat/prediction`，返回 `data`；不自动注入、不重复调用，调用方（管理台/脚本）按需触发。

#### 2.4.4 结构化判断 `POST /v2/chat/decisions`

- 请求体：

```json
{
  "model": "jev-decision",
  "input": "string 或 [{role:'user', content:'string 或 input_text parts'}]",
  "questions": [
    { "name": "q0", "type": "predicate", "instructions": "..." },
    { "name": "q1", "type": "choice", "instructions": "...", "choices": [{ "value": "a", "description": "..." }] },
    { "name": "q2", "type": "score", "instructions": "...", "levels": [{ "label": "low" }] }
  ],
  "safety_identifier": "可选"
}
```

- 约束（客户端校验，非服务端文档）：`input` ≤ 32KB，整体 payload ≤ 256KB，`questions` ≤ 128 个；`choice` 选项 `value` 只能是 string 或 boolean 且不可重复；`score` ≤ 10 档。
- 响应：`{ "id": "...", "model": "...", "answers": [...], "created": 123, "type": "...", "usage": { ... }, "credit": 0.5 }`
- 错误：业务 `code !== 0` 抛错并带 `requestId`；HTTP 429/529 客户端按 `retryOnRateLimit` 重试（默认不重试）。
- 头：`Authorization`、`Content-Type`、`User-Agent`、以及 `X-IDE-Type` / `X-IDE-Name` / `X-Conversation-ID` / `X-Conversation-Message-ID` / `X-Conversation-Request-ID` / `X-User-Id`。
- 默认模型：`jev-decision`（模块 `53335` 的常量）。

> 代理现状：已接。`POST /v1/workbuddy/chat/decisions` 校验 `input` ≤ 32KB、整体 ≤ 256KB、`questions` ≤ 128 后转发上游 `/v2/chat/decisions` 并返回原始响应（含 `answers`/`usage`/`credit`）；`model` 必填，默认值交给调用方（官方 CLI 默认 `jev-decision`）。

---

## 3. 配置、特性开关与模型目录

### 3.1 远端产品配置 `GET /v3/config`

- 查询参数：`repos[]`（客户端收集的 git 仓库地址列表；可空）。
- 请求头：`Authorization`、`X-Product`、`X-Requested-With: XMLHttpRequest`、`Connection: close`，以及客户端的通用身份头。
- 响应：`{ "code": 0, "data": { ...product... } }`。
- `data` 可能很大，字段远多于本地 `cli/product.json`：`models`、`agents`、`productFeatures`、`productFeatureExperiment`、`tokenUsageThresholds`、`prompts`、`billing`/`links` 等；`endpoint` / `stagingEndpoint` 会被客户端忽略。
- 客户端缓存：内存 8 分钟（`Lf=48e4`），失败冷却 15s，失败后指数重试（1/2/4/8/16s）；持久化到 localStorage 键 `cloud_product_config_cache`（按 `userId` 存，最多 20 条）；另有 `workbuddy-product-config.js` 的 spill 文件缓存 `~/.workbuddy/cache/acc-product-config-v3-<pid>-<uuid>.json` 与 `acc-product-config-v3.json`，最大 48KB，TTL 1728e5ms。
- 模型合并规则：以 `models[].id` 合并，本地字段被远端覆盖；`productFeatures.CommandsSmartMerge` 为真时 agents 用 SmartMerge。

> 代理现状：已接。`refresh_models()` 在拉取 `/v2/enterprises/personal/models` 后，best-effort 调用 `GET /v3/config`，按模型 id 把远端的 `reasoning`、`contextWindow`、`tags`、`url`/`api` 等字段合并进本地目录（远端覆盖本地，本地独有条目保留），结果缓存在 `ModelCache.remote_config`，管理台模型页可见更完整能力信息；`GET /admin/api/product-config` 可查看缓存配置与合并后的目录，`POST /v1/workbuddy/product-config/refresh` 强制刷新。`/v2/feature-flag/api/feature-flags/check` 通过 `GET /v1/workbuddy/feature-flags/check?ename=...` 暴露。

### 3.2 产品配置实验覆盖 `POST /v2/feature-flag/api/product-config`

- 查询参数 `repos[]`，无 body（或 body 省略）。
- 响应：`{ "code": 0, "data": { "exp_id": "...", "value": { ...覆盖字段... } } }`；`exp_id` 为空则忽略。
- 是 `/v3/config` 之上的 overlay（按实验覆盖 models / productFeatures 等）。
- 开关由 `/v3/config` 的 `productFeatureExperiment.{enabled,pollingEnabled,pollingIntervalMs}` 控制；最短轮询间隔 60s，默认 900s。

### 3.3 特性开关检查 `GET /v2/feature-flag/api/feature-flags/check`

- 查询参数：`ename=<flag>`，可选 `custom_value=<...>`。
- 响应：`{ "code": 0, "data": { "hit": true|false } }`。
- 客户端缓存 5s。

### 3.4 个人模型目录 `GET /v2/enterprises/personal/models`

- 头：`Authorization`、`X-User-Id` 等。
- 响应：`{ "code": 0, "data": { "models": [ { "id", "name", "vendor", "supportsToolCall", "supportsImages", "supportsReasoning", "onlyReasoning", "maxInputTokens", "maxOutputTokens", "credits", "reasoning": {...}, "contextWindow": {...}, "tags": [...], "url"?, "api"?, "useCustomProtocol"? } ] } }`。
- 客户端过滤掉 `tags` 含 `text-to-image` 的条目；`auto` / `default` 等 id 是合法入口。
- `url` + `api` 用于自定义模型：`api` ∈ `openai-responses` / `openai-codex-responses` / `azure-openai-responses` 时走 OpenAI Responses 协议；否则一律按 Chat Completions 补齐 `/chat/completions`；`useCustomProtocol=true` 时按 `url` 原样发。
- 代理当前使用的就是这个接口；**注意**：`cli/product.json` 自带的模型没有 `url`/`api`，线上目录才可能出现自定义模型字段。

---

## 4. 临时 API key

| 方法 | 路径 | 请求体 | 响应 |
| --- | --- | --- | --- |
| POST | `/v2/api-keys` | `{ "name": "workbuddy-connect-cloud-service", "expire_in_seconds": 900, "temporary": true }` | `{ "code": 0, "data": { "key": "ck_t_...", "expires_at": ... } }` |
| POST | `/agenttool/v1/tempkey` | `{}` | `{ "temp_key": "...", "expires_at": ... }` |

- 两个接口都要求桌面端已登录的 access token；`/v2/api-keys` 额外在 `data.key` 以 `ck_t_` 开头时判定成功。
- 用于 `connect_cloud_service` 工具，把临时 key 交给云端服务（miora 等）调用；不是给人直接当 API key 用的长期凭证。
- 关联工具端点：`/v2/user/cloudagent/*`（agent/instances/conversations/quota/orchestrator/default-assistant）与 `/v2/as/conversations/` 等云代理接口，属于云服务侧能力，代理未接入。

> 代理现状：**未接**（保持不接；仅云服务连接工具需要）。

---

## 5. 计费、签到与积分

5.11.8 使用的计费端点（客户端里同时出现 `/v2/billing/meter/...` 与不带 `/v2` 前缀的 `/billing/meter/...` 两种写法，取决于客户端基址；代理按 `/v2/...` 或资源接口的无前缀形式分别调用）：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/v2/billing/meter/checkin-activity-status`（也见 `/billing/meter/checkin-activity-status`） | 查询签到活动状态（代理已接） |
| POST | `/v2/billing/meter/daily-checkin`（也见 `/billing/meter/daily-checkin`） | 执行签到（代理已接） |
| POST | `/v2/billing/meter/get-user-resource-summary` | 个人资源汇总（代理实际用无 `/v2` 前缀的 `/billing/meter/get-user-resource-summary`） |
| POST | `/v2/billing/meter/get-user-resource-paid-packages` | 付费资源包分页（代理用 `/billing/meter/get-user-resource-paid-packages`） |
| POST | `/v2/billing/meter/get-user-resource-free-packages` | 免费资源包分页（代理用 `/billing/meter/get-user-resource-free-packages`） |
| POST | `/v2/billing/meter/get-enterprise-user-usage` | 企业用量（含 `limitNum=-1` 表示不限量，代理已接） |
| POST | `/billing/meter/checkin-status` | 旧版签到状态（客户端兼容分支，代理未用） |
| POST | `/v2/billing/meter/...` | 其余计费子路径均走同一前缀 |

- 这些接口都接受 `X-User-Id`（企业场景再带 `X-Enterprise-Id`/`X-Tenant-Id`）与 `Accept-Language`。
- 签到业务码：`1001` 已签到、`1002` 不可签、`1003` 活动结束（客户端/代理按此处理）。
- 响应有时是双层 `data.data` 包裹（企业用量尤其明显），解析要兼容。

> 代理现状：已覆盖本版 `checkin-activity-status` / `daily-checkin` / 资源汇总与三类资源包 / 企业用量；与 5.11.8 基本一致。

---

## 6. 其他辅助接口（代理可按需接入）

| 方法 | 路径 | 用途 |
| --- | --- | --- |
| GET | `/v2/geoblock` | 返回 `{ "ip": "..." }`，客户端据此判断地区；桌面端在 `/v2/geoblock` 与 `api.ipify.org` 间取一 |
| POST | `/v2/report` | 客户端遥测批量上报（`[{eventCode,timestamp,...}]`） |
| POST | `/v2/security-log-report/v1/logs` | OTLP 风格安全审计日志批量上报（受功能开关控制） |
| GET/POST | `/v2/accounts` | 账号列表/快照（旧版；新版用 `/v2/plugin/accounts`） |
| POST | `/v2/account/switch`、`/v2/login/enterprise/*` | 切换账号/企业 |
| GET | `/v2/enterprises/{enterpriseId}/member-custom-model-policy/user-check` | 企业自定义模型策略检查 |
| GET | `/v2/enterprises/{enterpriseId}/skill-upload-policy/user-check` | 企业技能上传策略检查 |
| GET | `/v2/enterprises/{enterpriseId}/connector-upload-policy/user-check` | 企业连接器上传策略检查 |
| POST | `/v2/chat/prediction` | 见 §2.4.3 |
| POST | `/v2/chat/decisions` | 见 §2.4.4 |

---

## 7. VLM 本地中转（桌面端内部，不是公网 API）

桌面端会在 `127.0.0.1` 起一个回环 HTTP 服务，把 `POST /skills/vlm/chat` 原样转发到上游 `/v2/chat/completions`：

- 上游 URL：`buildVlmUpstreamUrl(endpoint)` → `.../v2/chat/completions`。
- 上游头：`Authorization: Bearer <accessToken>` + `X-User-Id` + `X-Enterprise-Id`/`X-Tenant-Id` + `X-Domain` + `X-Product=SaaS` + `X-IDE-*` + `X-Private-Data: true` + `X-Agent-Intent=craft` + `X-Agent-Purpose=conversation` + `x-codebuddy-request: 1` + trace 头 + `acp-connection-id`，并转发客户端允许的非 hop-by-hop 头（带有本地 `x-workbuddy-mcp-context` 校验）。
- 模型：`kinfra-office-agent`。
- 会话上下文：每个本地 session 生成随机 token 和签字信封；上游 401 时桌面端刷新令牌并重放一次。
- 网络限制：只接受回环 Host、无 Origin、只允许 `POST /skills/vlm/chat`；响应流式透传。

> 对代理的意义：这是桌面端“模型请求走本地网关”的内部实现，**不需要**在反向代理里实现；但如果要做 VLM/视觉类兼容层，可参考它的头组合。

---

## 8. 与 `workbuddy-proxy` 的差距清单

以当前 `reverse-proxy` 源码为准（`src/upstream.rs` / `src/api/*.rs` / `src/credits.rs`）：

| 项 | 5.11.8 行为 | 代理现状 | 影响/建议 |
| --- | --- | --- | --- |
| `/v2/chat/completions` | 主入口，流式 chat | 已接 | 保持 |
| 请求头 | 新增 `X-Agent-Purpose`、`X-Agent-Runtime`、`X-Compaction`、`X-Context-Compacted`、`X-Root-Request-ID`、`X-Parent-Conversation-ID`、trace 头 | 已发 | 固定头（`X-Agent-Purpose=conversation`、`X-Agent-Runtime=local-agent`、`X-Private-Data=true`、`X-Product-Version`/`X-Client-*`、trace 头）每次携带；`X-Compaction`/`X-Context-Compacted`/`X-Root-Request-ID`/`X-Parent-Conversation-ID` 仅透传客户端显式提供的值 |
| `cache_retention` | 桌面端/CLI 默认 `long` | 已发 | `apply_chat_defaults()` 默认补 `long`，调用方显式传 `short` 时保留 |
| `reasoning_summary` | 启用思考/带 effort 时自动 `auto` | 已发 | 模型 `supportsReasoning` 或请求带 `reasoning_effort` 时补 `auto`；`reasoning_effort=none` 时不补；`reasoning_effort` 归一化并丢弃未知值 |
| `extra_vars` | `growthEvent` / `initiator` | 已发（`initiator`） | 未传时按最后一条消息推断 `initiator`（最后是 user 则 `user`，否则 `agent`）；`growthEvent` 不伪造 |
| `stream_options` | CLI 支持 `include_usage` | 代理主动删除 | 代理自身聚合终帧 usage 已能工作；保持现状即可 |
| 容量队列 `6020/6021/6022` | 明确队列语义 + `retry_after` / `queue_position` | 已识别并映射为 429 | 不冷却、不换号（避免队列被打散）；HTTP 响应带 `Retry-After`，错误体带 `code`/`retry_after`/`data`；流内队列帧映射到三种协议的 rate-limit 错误 |
| 队列查询/取消 | `/v2/chat/queue/status|cancel` | 已接 `/v1/workbuddy/queue/{status,cancel}` | 使用同一账号池与身份头；透传 `X-Conversation-*`；失败不冷却账号 |
| 模型繁忙度 | `/v2/chat/busy` | 已接 `/v1/workbuddy/chat/busy` | 返回上游 `data` 数组，不影响推理 |
| 额度预估 | `/v2/chat/prediction` | 已接 `/v1/workbuddy/chat/prediction` | body 原样转发，返回 `data` |
| 决策判断 | `/v2/chat/decisions` | 已接 `/v1/workbuddy/chat/decisions` | 按客户端约束校验后转发，返回原响应 |
| `/v3/config`、`/v2/feature-flag/api/*` | 产品配置+实验覆盖+开关 | 已接 `/v3/config`（模型目录合并）与 `feature-flags/check` | 合并 `models` 的 `reasoning`/`contextWindow`/`tags`/`url`/`api`；`GET /admin/api/product-config` 查看，`POST /v1/workbuddy/product-config/refresh` 刷新；`product-config` overlay 未接 |
| `/v2/enterprises/personal/models` | 已用于模型目录 | 已接 | 保持；注意自定义模型的 `url`/`api` 字段 |
| usage `credit` / 缓存字段 | 响应 `usage` 新增 | 已透传并统计 | `RequestRecord` 记录 `credit` 与缓存 token，管理台日志详情展示 |
| 登录 handoff/logout/device-code | 新增端点 | 已接 logout 与 device-code | `POST /admin/api/accounts/{id}/logout`、`POST /admin/api/login/device`；handoff 仍可用现有 `state/token` 流程替代 |
| 临时 API key | `/v2/api-keys`、`/agenttool/v1/tempkey` | 未接 | 仅云服务连接工具需要，代理不必接 |
| 计费/签到 | 端点与代理一致 | 已接 | 保持 |
| VLM 本地中转 | 桌面端内部回环服务 | 不适用 | 不需要在代理实现 |

---

## 9. 复现与取证位置

桌面端解包目录：`/home/lsyes/WorkBuddy5.11.8/resources/app_extracted/`（`app.asar` 解包结果）。

| 主题 | 文件 | 线索 |
| --- | --- | --- |
| 产品配置与模型 | `cli/product.json` | `endpoint`、`officialEndpoints`、`models`、`authentication.attributes.prefixPath` |
| 对话/请求头/CLI | `cli/dist/codebuddy-lite-wb.mjs` | 常量模块 `63355`、`prepareChatCompletionsBody`、`chat/completions`、`injectReasoningSummaryIfNeeded`、`cache_retention` |
| 登录/刷新/handoff | `main/common2.js` | `/v2${prefixPath}/auth/state`、`auth/token`、`login/account`、`auth/token/refresh`、`auth/handoff/info|token` |
| 账号快照/登录页 | `main/account.js` | `/v2/plugin/device/auth/code`、`/console/client-login` |
| 网关头/VLM 转发 | `main/server.js` | `applyGatewayHeaders`、`VlmProxy`、`/skills/vlm/chat`、`buildVlmGatewayHeaders` |
| 产品配置拉取 | `main/common.js` | `CloudProductManager.fetchFromRemote`、`/v3/config` |
| 实验/开关 | `main/workbuddy-auth-product-coordinator.js`、`main/server.js` | `feature-flag/api/product-config`、`feature-flag/api/feature-flags/check` |
| 队列 | `main/conversations.js` | `readQueueStatus`、`cancelQueue`、`CapacityQueueManager`、`6020/6021/6022` |
| 额度预估 | `main/server.js`、`renderer/assets/workbuddy-provider-BKsHSHru.js` | `/v2/chat/prediction`、`buildFirstRoundPayload`、`CreditPredictionCollector` |
| 决策 | `cli/dist/codebuddy-lite-wb.mjs` | `/v2/chat/decisions`、`DecisionService` |
| 繁忙度 | `renderer/assets/common-DsqQVhiZ.js` | `/v2/chat/busy`、`fetchModelBusyLevels` |
| 临时 key | `main/server.js` | `/v2/api-keys`、`/agenttool/v1/tempkey`、`requestTempKey` |
| 地理封锁 | `main/module-base.js`、`cli/dist/codebuddy-lite-wb.mjs` | `/v2/geoblock` |
| 计费/签到 | `main/account.js`、`main/server.js` | `checkin-activity-status`、`checkin-status`、`billing/meter/*` |

> 说明：本地 `~/.workbuddy/logs/2026-12-31/*` 里也能看到 `/v3/config`、`/v2/feature-flag/api/product-config`、`/v2/plugin/auth/token/refresh` 的真实请求记录，可作为线上确实在调用这些接口的旁证。

---

## 10. 备注（未验证点）

- 本报告未实际调用上游，队列错误码的 HTTP 状态码、`decisions` 的 `answers` 具体结构、`/v2/chat/busy` 的真实取值域均按客户端解析代码推断。
- `/v3/config` 的响应体随实验/账号变化很大，报告只列了客户端会读取的字段类别，不保证字段全集。
- `cli/product.json` 的静态 `endpoint = https://www.workbuddy.cn` 只是登录/拉起页基址；实际推理与多数 `/v2`、`/v3` API 走 `https://copilot.tencent.com`（日志中可确认）。代理默认用后者即可，建议对 `officialEndpoints` 做失败兜底。
