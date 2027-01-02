# WorkBuddy Proxy

把本机 WorkBuddy 账号变成一个兼容 **OpenAI / Anthropic / Responses API** 的本地网关，并提供中文管理台。支持多账号轮询、自动续期、SSE 流式输出、工具调用、图片输入和 WorkBuddy 桌面端登录态同步。

## 快速开始

需要 Rust 1.80+；构建管理台还需要 Node.js 18+。

```bash
make build
./target/release/workbuddy-proxy
```

默认监听 `http://127.0.0.1:8317`。启动日志会打印管理台地址、管理令牌和 API 地址，管理令牌也可从 `data/admin_token.txt` 读取。

1. 打开 <http://127.0.0.1:8317/>，使用管理令牌登录。
2. 在「账号池」通过扫码 / 短信登录添加账号，或导入本机 WorkBuddy 登录态（默认路径 `~/.local/share/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info`），也可手动填写 access token / refresh token。
3. 在「接入密钥」创建 `sk-wb-...` 客户端密钥。

修改前端后需要重新执行 `make build`，因为管理台静态资源会被嵌入二进制。

## 客户端接入

### OpenAI

Base URL 为 `http://127.0.0.1:8317/v1`，`model` 填管理台「模型目录」中的上游模型 ID（默认 `auto`）。

```bash
curl http://127.0.0.1:8317/v1/chat/completions \
  -H "Authorization: Bearer sk-wb-..." \
  -H "Content-Type: application/json" \
  -d '{"model":"deepseek-v4.1-flash","messages":[{"role":"user","content":"你好"}],"stream":true}'
```

### Anthropic / Claude Code

```bash
export ANTHROPIC_BASE_URL="http://127.0.0.1:8317"
export ANTHROPIC_AUTH_TOKEN="sk-wb-..."
export ANTHROPIC_MODEL="deepseek-v4.1-flash"
claude
```

支持 `/v1/messages`、`/v1/messages/count_tokens`、流式、图片、`tool_use` / `tool_result` 以及扩展思考。

### Responses API / Codex CLI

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

支持 `instructions` / `input`、函数/自定义/namespace 工具、图片降级、推理、SQLite 持久化的 `previous_response_id`、keepalive、`response.incomplete` 和完整流式事件。请求带工具时默认注入续跑约束，避免编码代理只回复文字就提前结束；设置 `WB_RESPONSES_NUDGE=0` 可关闭。实现细节见 [docs/responses-api.md](docs/responses-api.md)。

## 配置

复制 [config.example.toml](config.example.toml) 为 `config.toml` 后按需修改。优先级从高到低：环境变量 > `config.toml` > 管理台设置 > 内置默认值。`config.toml` 中未显式写出的轮询字段不会覆盖管理台保存的值。

常用环境变量：

| 变量 | 说明 | 默认值 |
| --- | --- | --- |
| `WB_DATA_DIR` | 数据和密钥目录 | `data` |
| `WB_CONFIG` | 配置文件路径 | `config.toml` |
| `WB_PROXY_BIND` | 监听地址 | `127.0.0.1:8317` |
| `WB_ADMIN_TOKEN` | 管理令牌 | 读取/生成 `data/admin_token.txt` |
| `WB_UPSTREAM_ENDPOINT` | WorkBuddy 上游地址 | `https://copilot.tencent.com` |
| `WB_REQUIRE_API_KEY` | 是否校验客户端密钥 | `true` |
| `WB_LOCAL_AUTH_PATH` | 本机登录态文件 | `~/.local/share/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info` |
| `RUST_LOG` | 日志过滤规则 | `workbuddy_proxy=info,tower_http=warn` |

### 开机自启

```bash
mkdir -p ~/.config/systemd/user
cp deploy/workbuddy-proxy.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now workbuddy-proxy
```

示例 unit 假定项目位于 `~/reverse-proxy`，路径不同时请修改 `WorkingDirectory` 和 `ExecStart`。

## 运行说明

- **多账号池**：支持轮询、最少使用、加权随机三种策略；429、5xx 和网络错误会冷却并切换账号，401/403 会先刷新令牌再重试。
- **自动续期**：后台定时刷新临期令牌。refresh token 是单次轮换的，代理和桌面端同时刷新同一账号可能触发 `12153 refresh token revoked`；使用代理扫码/短信登录后，建议让代理作为唯一续期方。
- **会话隔离**：优先透传客户端的 `X-Conversation-*` 请求头，否则从显式会话标识派生稳定 UUID；没有会话标识时每次生成新 ID。历史中的重复 thinking / reasoning 会归一化，避免上下文污染和无限增长。
- **WorkBuddy 兼容层**：对齐 WorkBuddy 5.11.8 请求头、模型目录与 `/v1/workbuddy/*` 辅助接口，并处理上游队列错误。
- **每日签到与积分**：自动签到默认关闭；积分余额与 72 小时内到期项可在管理台查看。

管理 API 需要 `Authorization: Bearer $WB_ADMIN_TOKEN` 或 `x-admin-token`，覆盖账号、登录、模型、密钥、设置、日志、签到和积分等管理功能；`/health` 为健康检查。接口与配置细节见 [config.example.toml](config.example.toml)；上游协议细节见 [docs/workbuddy-api-5.11.8.md](docs/workbuddy-api-5.11.8.md)。

## 数据与安全

- `data/state.json` 保存账号令牌、客户端密钥、设置与日志，权限为 `600`；`data/` 已被 `.gitignore` 忽略。
- 默认只监听 `127.0.0.1`，CORS 默认 `*`。如需对外暴露，请启用 API key、收紧 CORS 并配置 TLS 反向代理。
- 管理令牌等同最高权限。泄露后修改 `WB_ADMIN_TOKEN` 并重启，或删除 `data/admin_token.txt` 后重启。

## 开发

```bash
make check          # fmt + clippy + tsc + cargo test
make smoke-local    # 本地启停与路由冒烟测试，不需要账号或上游额度
./scripts/smoke.sh  # 对运行中的实例做端到端测试
```

## 常见问题

- **页面提示 `UI is not built`**：执行 `make build`。
- **401 invalid API key**：检查「接入密钥」页面中的密钥；`/v1` 同时接受 `Authorization: Bearer` 和 `x-api-key`。
- **503 no_available_account**：账号池为空，或所有账号正在冷却/失效；到管理台检查账号状态。
- **12153 refresh token revoked**：账号会话已被吊销，重新扫码、短信登录或导入新的桌面端登录态。
- **上游 model not found**：使用「模型目录」中的上游模型 ID。
- **端口被占用**：设置 `WB_PROXY_BIND=127.0.0.1:8318` 或修改 `config.toml`。

## License

GPL-3.0-or-later，详见 [LICENSE](LICENSE)。
