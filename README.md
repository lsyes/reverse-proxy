# WorkBuddy Proxy

把本机 WorkBuddy 桌面端账号变成一个 **OpenAI / Anthropic 兼容** 的本地 API 网关，并提供中文管理台。适合给 Claude Code、Cline、Continue、OpenAI SDK、LangChain 等工具使用。

- 多账号池：轮询 / 最少使用 / 加权随机三种调度策略
- 自动续期：access token 快过期时自动调用 WorkBuddy 刷新接口，失败自动冷却并换号重试
- 多协议：`/v1/chat/completions`（OpenAI）、`/v1/responses`（OpenAI Responses / Codex CLI）与 `/v1/messages`（Anthropic），包含 SSE 流式转发、工具调用和图片输入
- 本机会话同步：可直接导入 WorkBuddy 桌面端的登录态，并跟随桌面端刷新令牌
- 管理台：运行概览、账号池、模型目录、接入密钥、在线调试、调用日志、设置
- 数据本地化：状态保存在 `data/state.json`（权限 `600`），默认只监听 `127.0.0.1`

## 快速开始

### 依赖

- Rust 1.80+（项目使用 edition 2021）
- Node.js 18+（仅构建前端时需要）

### 构建

```bash
make build
# 等价于:
#   cd web && npm ci && npm run build
#   cargo build --release
```

生成的可执行文件：`target/release/workbuddy-proxy`。

> `web/dist/` 会被编译进二进制（rust-embed），所以修改前端后需要重新执行 `cargo build --release`。`build.rs` 会在 `web/dist` 变化时触发重新编译。

### 启动

```bash
./target/release/workbuddy-proxy
```

启动后会打印 Web UI、OpenAI/Anthropic 地址和管理令牌，例如：

```text
  Web UI       http://127.0.0.1:8317/
  OpenAI API   http://127.0.0.1:8317/v1
  Anthropic    http://127.0.0.1:8317/v1/messages
  Admin token  wbadmin_...
  API key      sk-wb-...
```

### 首次使用

1. 打开 <http://127.0.0.1:8317/>，用终端打印的管理令牌登录（也可读取 `data/admin_token.txt`）。
2. 在「账号池」点击 **扫码 / 短信登录**：可以直接用手机扫码打开 WorkBuddy 官方登录页，或输入手机号获取短信验证码。登录成功后令牌会直接写入账号池，**不需要登录 WorkBuddy 桌面端**。
3. 也可以点击 **导入本机账号**，导入 WorkBuddy 桌面端的登录态：
   `~/.local/share/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info`
   如果桌面端不在默认路径，可在「设置」里修改「本机认证文件」。
4. 也可以手动添加账号：粘贴 accessToken（可选 refreshToken），UID 留空会自动从 JWT 解析。
5. 在「接入密钥」新建客户端密钥，供其他 Agent 使用。

## 配置

配置文件为项目目录下的 `config.toml`（可用 `WB_CONFIG` 指定其他路径），完整示例见 [config.example.toml](config.example.toml)。

- `config.toml` / 环境变量中**显式写出**的轮询配置会覆盖管理台保存的设置；
- 没有写出的字段不会覆盖 `data/state.json` 里由管理台保存的值；
- 上游地址、监听地址、管理令牌只能通过配置或环境变量修改。

优先级（从高到低）：命令行环境变量 > `config.toml` > 管理台保存值 > 内置默认值。

### 环境变量

| 变量 | 说明 | 默认值 |
| --- | --- | --- |
| `WB_DATA_DIR` | 数据目录（`state.json`、`admin_token.txt`） | `data` |
| `WB_CONFIG` | 配置文件路径 | `config.toml` |
| `WB_PROXY_BIND` | 监听地址 | `127.0.0.1:8317` |
| `WB_ADMIN_TOKEN` | 管理令牌 | 读取/生成 `data/admin_token.txt` |
| `WB_UPSTREAM_ENDPOINT` | WorkBuddy 上游地址 | `https://copilot.tencent.com` |
| `WB_REQUIRE_API_KEY` | 是否要求客户端密钥（`1`/`true`/`yes`） | `true` |
| `WB_LOCAL_AUTH_PATH` | 本机 WorkBuddy 登录态文件 | 见上方默认路径 |
| `RUST_LOG` | 日志级别，例如 `workbuddy_proxy=debug,tower_http=info` | `workbuddy_proxy=info,tower_http=warn` |

### 开机自启（可选，systemd user 服务）

```bash
mkdir -p ~/.config/systemd/user
cp deploy/workbuddy-proxy.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now workbuddy-proxy
systemctl --user status workbuddy-proxy
```

示例假定项目位于 `~/reverse-proxy`，如不同请修改 unit 里的 `WorkingDirectory` 与 `ExecStart`。

## 客户端接入

### OpenAI 兼容

Base URL：`http://127.0.0.1:8317/v1`

```bash
curl http://127.0.0.1:8317/v1/chat/completions \
  -H "Authorization: Bearer sk-wb-..." \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek-v4.1-flash",
    "messages": [{"role": "user", "content": "你好"}],
    "stream": true
  }'
```

`model` 可使用管理台「模型目录」里的任意上游模型 id。请求未提供 `model` 时使用设置里的「默认模型」（默认 `auto`）。

Python OpenAI SDK：

```python
from openai import OpenAI

client = OpenAI(
    base_url="http://127.0.0.1:8317/v1",
    api_key="sk-wb-...",
)
print(client.chat.completions.create(
    model="deepseek-v4.1-flash",
    messages=[{"role": "user", "content": "你好"}],
).choices[0].message.content)
```

### Anthropic / Claude Code

```bash
export ANTHROPIC_BASE_URL="http://127.0.0.1:8317"
export ANTHROPIC_AUTH_TOKEN="sk-wb-..."
export ANTHROPIC_MODEL="deepseek-v4.1-flash"
claude
```

- 同时支持 `Authorization: Bearer <key>` 和 `x-api-key: <key>`；
- 支持 `/v1/messages/count_tokens`（为保证 Claude Code 的上下文统计正常工作，使用本地保守估算）；
- 支持流式、system、图片、`tool_use` / `tool_result` 转换；
- 上游藏在 `content` 里的 DSML 工具调用会在本路由同样被回收成 `tool_use` 块（流式与非流式都支持），不会把原始标记当正文吐给客户端；
- 扩展思考：`thinking.budget_tokens` 按档位映射（<4096 → `low`，4096–16383 → `medium`，≥16384 → `high`），自适应思考（`type: "adaptive"`）按 `high` 转发；`thinking.type = "disabled"` 不发送思考档位。只有客户端显式开启思考时才回 `thinking` 块，并附带非空 `signature`（流式为 `signature_delta`）——未签名的 thinking 块会被部分客户端判定为普通文本，下一轮回放时把思维链泄漏进可见对话。

管理令牌本身也可作为特权 API key 使用（便于调试台直接调用），但建议给每个客户端单独创建密钥。

### Responses API（Codex CLI、OpenAI Agents SDK）

Codex CLI 等新客户端默认走 Responses 协议，直接用 `/v1` 作为 base URL 即可：

```toml
# ~/.codex/config.toml
model_provider = "workbuddy"
model = "hy4free"

[model_providers.workbuddy]
name = "WorkBuddy Proxy"
base_url = "http://127.0.0.1:8317/v1"
wire_api = "responses"
env_key = "WORKBUDDY_API_KEY"
```

```bash
export WORKBUDDY_API_KEY="sk-wb-..."
```

`POST /v1/responses` 支持：

- `instructions` 与 `input`（字符串，或 `message` / `function_call` / `function_call_output` / `input_image` 等条目）→ 上游 `messages`；
- 扁平 `tools[]` → chat `tools[]`，`tool_choice`、`parallel_tool_calls` 透传；
- 自定义工具（`type: "custom"`，Codex 的 `apply_patch` 就是这种，载荷由 lark 语法约束）会被包装成只收一个 `input` 字符串的 function，回包时再还原成 `custom_tool_call` 条目——否则客户端只认自定义条目，会把补丁静默丢掉；
- `max_output_tokens` → `max_tokens`，`text.format` → `response_format`，`reasoning.effort` → `reasoning_effort`（`auto`/未知档位不转发，回包在 `response.reasoning.effort` 回显）；
- 流式输出完整的 `response.*` 事件序列（`output_item.added`、`output_text.delta`、`function_call_arguments.delta`、`output_item.done`、`completed`），上游以文本形态藏在 `content` 里的工具调用会被还原成 `function_call` 条目；
- `previous_response_id` 在同一进程内可续接上下文（最多保留 64 条；客户端自行带全量 `input` 时不依赖它）；
- 请求带工具时，会在最后一条用户消息之后插入一段“续跑约束”系统提示：任务没做完就必须带工具调用，不要用“我正在…”顶替动作。编码代理靠“回复里有没有工具调用”判断回合是否结束，模型一旦只输出文字就会把控制权交回给人，表现为“改了一半就停”。设 `WB_RESPONSES_NUDGE=0` 可关闭该提示做对照。

响应不做持久化，`GET /v1/responses/{id}` 会返回 404。

## 会话身份与上下文卫生

上游按请求头里的 `X-Conversation-*` 识别“同一次对话”，官方客户端会在一次会话内复用同一个 `X-Conversation-ID`。代理的规则是：

- 客户端自带非空的 `X-Conversation-ID` / `X-Conversation-Request-ID` / `X-Conversation-Message-ID` 时原样转发；
- 否则用客户端显式声明的会话标识（`x-session-id`、`x-claude-code-session-id`、`x-opencode-session`，或请求体里的 `session_id` / `prompt_cache_key` / `conversation_id`）派生一个稳定的 UUID，让同一会话的各轮落在同一条上游对话里；
- 两者都没有时**每个请求生成新的 UUID**。绝不能按账号派生——那会把主代理、子代理和所有客户端的对话拼成一条，另一条对话的思考过程可能回灌进来，上下文也会随运行时间无限增长。请求/消息 ID 每次上游调用重新生成，账号重试时保持不变。

另一处上下文卫生：客户端会把上一轮 assistant 消息里的 `reasoning_content` / `reasoning` / `thinking` 等字段原样带回。代理把它们统一折叠成单份 `reasoning_content`，同时清掉空文本、跨轮重复副本和 `content` 数组里的 `thinking` / `reasoning` / `reasoning_text` / `redacted_thinking` / `summary_text` part，既保留模型的历史思考，也避免长会话里同一段思维链越积越多。Responses 输入里的 `reasoning` item 会取其 summary 合并进会话历史中的 assistant 消息；Anthropic 输入里的 thinking block 进入标准 chat 消息前同样会归一化，不把签名当正文回放。

## 账号轮询与令牌刷新

- **round_robin**：按顺序轮流使用可用账号；
- **least_recent**：优先使用最久未使用的账号；
- **weighted**：按账号权重随机选择。

单个请求最多尝试「单请求最多尝试账号数」个账号。上游返回 429、5xx 或网络错误时，该账号会进入冷却；401/403 会先尝试刷新令牌再重试。冷却时长可在「设置」调整。

后台每分钟检查一次令牌有效期，并在临期时刷新；同时按设置同步本机 WorkBuddy 登录态文件。代理刷新令牌后不会回写桌面端的登录文件，因此建议优先把桌面端和代理的令牌都保持可用；如果桌面端重新登录，代理会在下一次同步时采用更新的令牌。

WorkBuddy 的 refresh token 是一次性轮换的：同一登录态被桌面端和代理同时持有/刷新时，后刷新的一方会被上游判定为令牌重放，返回 `12153 refresh token revoked` 并吊销整条令牌链。使用代理自带的扫码或短信登录后，建议退出桌面端（或至少不要同时让桌面端刷新同一账号），让代理成为唯一的续期方。

## 管理 API

除 `/health` 与 `/admin/api/login` 外，`/admin/api/*` 需要管理令牌：

```bash
curl -H "Authorization: Bearer $WB_ADMIN_TOKEN" http://127.0.0.1:8317/admin/api/overview
# 或 -H "x-admin-token: $WB_ADMIN_TOKEN"
```

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/health` | 健康检查 |
| `GET` | `/admin/api/overview` | 汇总、账号健康度、最近请求 |
| `GET/POST` | `/admin/api/accounts` | 列出 / 添加账号 |
| `PATCH/DELETE` | `/admin/api/accounts/{id}` | 修改 / 删除账号（支持替换令牌） |
| `POST` | `/admin/api/accounts/{id}/refresh` | 强制刷新令牌 |
| `POST` | `/admin/api/accounts/{id}/test` | 连通性测试 |
| `GET` | `/admin/api/checkin` | 每日签到汇总（默认关闭，需在设置开启） |
| `POST` | `/admin/api/accounts/{id}/checkin` | 手动触发单个账号签到 |
| `GET` | `/admin/api/credits` | 账号池积分余额汇总与 72h 内到期列表 |
| `POST` | `/admin/api/accounts/{id}/credits/refresh` | 强制刷新单账号积分快照 |
| `POST` | `/admin/api/accounts/import-local` | 导入本机登录态 |
| `POST` | `/admin/api/login/handoff/start` | 发起扫码/浏览器登录，返回官方登录页地址 |
| `GET` | `/admin/api/login/handoff/poll?state=…` | 轮询扫码/浏览器登录结果 |
| `POST` | `/admin/api/login/sms/start` | 创建手机号登录会话 |
| `POST` | `/admin/api/login/sms/send` | 发送短信验证码 |
| `POST` | `/admin/api/login/sms/verify` | 校验短信验证码并完成登录 |
| `GET` | `/admin/api/models?refresh=1` | 模型目录（可强制刷新） |
| `GET/POST` | `/admin/api/keys` | 列出 / 创建客户端密钥 |
| `DELETE` | `/admin/api/keys/{id}` | 删除密钥 |
| `GET/PUT` | `/admin/api/settings` | 读取 / 保存设置 |
| `GET` | `/admin/api/logs` | 最近 100 条请求与总计 |
| `GET` | `/admin/api/info` | 版本、监听地址、上游地址 |
| `POST` | `/admin/api/login/device?target=/` | 申请浏览器一次性登录码，返回 `/console/client-login` 链接 |
| `POST` | `/admin/api/accounts/{id}/logout` | 吊销该账号在上游的服务端会话（需要 refresh token） |
| `GET` | `/admin/api/product-config` | 查看最近一次 `/v3/config` 与合并后的模型目录 |

## 每日签到与积分可见性（默认关闭/只读）

- **每日签到**：`Settings.checkin_enabled` 默认 `false`，开启后后台每 10 分钟巡检一次，对可用账号查询 `checkin-activity-status`，未签到才调用 `daily-checkin`。同一账号每天最多一次真实领取（`1001` 也按已签处理），单账号最少间隔 `checkin_interval_secs`（默认 1800）。`1002` 记 `not_eligible`、`1003` 记 `ended` 并停止后台重试；401 先刷新令牌再重试一次。可在账号页手动「签到」排障。
- **积分余额**：只读调用 `get-user-resource-summary` 与 paid/free packages 分页，按客户端口径分为套餐基础/套餐赠送/购买积分/平台奖励四组；任一来源失败保留上次快照并标 `stale`，不覆盖上一次成功数据。后台默认每 1800 秒刷新一次，设为 0 可完全关闭自动刷新。企业账号走 `get-enterprise-user-usage`（`limitNum=-1` 显示「不限量」）。
- 配置示例见 `config.example.toml` 的 `[checkin]` 与 `[credits]`。

## WorkBuddy 5.11.8 兼容层

代理的上游请求已对齐 WorkBuddy 桌面端 5.11.8（内置 CLI 2.176.0）的真实形态：

- 默认 UA 为 `WorkBuddy/5.11.8 WorkBuddy/5.11.8 CLI/2.176.0`，默认 `product_version = 5.11.8`，`X-Product = SaaS`（部署类型），并补齐 `X-Client-Version` / `X-Client-Platform` / `X-Client-Product`、`X-Agent-Purpose=conversation`、`X-Agent-Runtime=local-agent`、`X-Private-Data=true` 以及 `traceparent` / `b3` / `X-B3-*` / `X-Trace-ID` 链路追踪头；`X-Domain` / `X-Enterprise-Id` / `X-Tenant-Id` 取账号的登录域与企业信息（本机导入时自动带出）。
- 聊天请求体补齐 `cache_retention=long`（调用方可用 `short` 覆盖）、`reasoning_summary=auto`（模型支持 reasoning 或带 `reasoning_effort` 时）、`extra_vars.initiator`（按最后一条消息推断）。`reasoning_effort` 只转发 `minimal`/`low`/`medium`/`high`/`xhigh`/`max`/`none`，未知值丢弃。`stream_options` 仍主动删除（上游不接受，usage 在终帧自带）。
- 容量队列错误 `6020/6021/6022` 不再被当成普通上游错误冷却/换号：直接返回 HTTP 429 + `Retry-After`，错误体带 `code`/`retry_after`/`data`，SSE 流内的队列帧同样映射；避免把排队中的请求打散到别的账号。
- 模型目录拉取 `/v2/enterprises/personal/models` 后会 best-effort 合并 `GET /v3/config` 的 `models`（按 id，远端覆盖本地），补上 `reasoning`、`contextWindow`、`tags`、`url`/`api` 等元数据；结果在 `GET /admin/api/product-config` 可见。
- 新增的卫星接口（与 `/v1` 同样的 API key 鉴权，失败不冷却账号）：
  - `POST /v1/workbuddy/queue/status`、`POST /v1/workbuddy/queue/cancel`（body `{model}`）
  - `POST /v1/workbuddy/chat/busy`（body `{models:[...]}`）
  - `POST /v1/workbuddy/chat/prediction`（body 原样转发）
  - `POST /v1/workbuddy/chat/decisions`（校验 input ≤ 32KB、payload ≤ 256KB、questions ≤ 128）
  - `GET /v1/workbuddy/feature-flags/check?ename=...`
  - `POST /v1/workbuddy/product-config/refresh`
- `usage` 里的 `credit` 与 `prompt_cache_*` 字段会透传，并记录到调用日志（管理台日志详情显示「消耗额度」与「缓存 Token」）。

## 数据与安全

- `data/state.json` 保存账号令牌、API 密钥、设置、统计与最近请求日志，文件权限为 `600`；
- 令牌以明文保存在本地，请勿提交到版本库（`.gitignore` 已忽略 `data/`）；
- 默认只监听 `127.0.0.1`。如果改成 `0.0.0.0` 暴露到局域网/公网，请务必启用客户端密钥、配置反向代理 TLS，并限制来源；
- 默认 CORS 为 `*`，可通过 `config.toml` 的 `cors_origins` 收紧；
- 管理令牌等同于最高权限，泄露后请删除 `data/admin_token.txt`（或修改 `WB_ADMIN_TOKEN`）并重启。

## 开发

```bash
make check          # fmt + clippy + tsc + test
make smoke-local    # 在允许监听 loopback 端口的环境中验证本地生命周期
make web            # 构建管理台
./scripts/smoke.sh  # 对运行中的实例做端到端冒烟测试
```

`smoke-local` 使用空的临时数据目录和 `127.0.0.1:18317`（`WB_SMOKE_PORT` 可覆盖），不需要 WorkBuddy 账号或上游额度。

目录结构：

```text
src/
  main.rs        启动、路由、后台任务
  config.rs      config.toml / 环境变量
  conversation.rs 上游会话/请求 ID 的解析与派生
  state.rs       账号池、轮询、刷新、模型缓存、共享状态
  store.rs       数据持久化、JWT 解析
  upstream.rs    WorkBuddy 上游客户端
  sse.rs         SSE 解析
  tokens.rs      count_tokens 估算
  api/
    mod.rs       Axum 路由、鉴权、静态资源
    openai.rs    OpenAI 兼容接口
    responses.rs OpenAI Responses 兼容接口
    anthropic.rs Anthropic 兼容接口
    workbuddy.rs WorkBuddy 5.11.8 卫星接口与登录扩展
    admin.rs     管理 API
web/              React + Vite 管理台
docs/             协议实现手册（docs/responses-api.md、docs/workbuddy-api-5.11.8.md）
data/             运行数据（不提交到 git）
```

协议的完整实现手册（字段映射、工具桥接、事件序列、坑位清单、排障决策树、开源实现对照）见 [docs/responses-api.md](docs/responses-api.md)。

WorkBuddy 5.11.8 上游接口调查（对话、队列、额度预估、繁忙度、产品配置、计费、登录等端点与请求头字段）见 [docs/workbuddy-api-5.11.8.md](docs/workbuddy-api-5.11.8.md)。

## 常见问题

**页面提示 “UI is not built”**
前端没有构建，或构建后没有重新编译 Rust。执行 `make build`。

**401 invalid API key**
客户端没有带密钥，或密钥被删除；检查「接入密钥」页面与请求头。`/v1` 同时接受 `Authorization: Bearer` 和 `x-api-key`。

**503 no_available_account**
账号池为空，或所有账号都在冷却/失效。到「账号池」查看状态并测试连通性，必要时刷新或替换令牌。

**12153 refresh token revoked**
登录会话已被上游吊销（常见于代理和桌面端共用一个账号并分别刷新）。重新登录即可恢复：在「账号池」使用 **扫码 / 短信登录**，或在桌面端重新登录后导入本机账号。重复导入同一份旧 `workbuddy-desktop.info` 不会恢复。

**上游 model not found**
`model` 必须是「模型目录」中的上游模型 id（例如 `deepseek-v4.1-flash`），不能是 Claude/OpenAI 的模型名，除非该名称确实在上游目录中。

**端口被占用**
用 `WB_PROXY_BIND=127.0.0.1:8318 ./target/release/workbuddy-proxy` 临时换端口，或修改 `config.toml`。

## License

GPL-3.0-or-later（GNU General Public License v3.0 或更新版本），见 [LICENSE](LICENSE)。

本项目为自由软件：你可以依据自由软件基金会发布的 GNU 通用公共许可证（第 3 版或你选择的任何更新版本）条款重新分发和/或修改它。

本程序基于“有用”的目的分发，但不提供任何担保，甚至不提供适销性或特定用途适用性的默示担保。详见 GNU 通用公共许可证。
