import { useEffect, useState } from "react";
import { api, del, formatNumber, formatRelative, post } from "../api";
import { Icon } from "../components/Icon";
import {
  Badge,
  Button,
  CodeBlock,
  ConfirmDialog,
  CopyButton,
  EmptyState,
  ErrorBanner,
  Field,
  Modal,
  PageHeader,
  Segmented,
  Skeleton,
  useToast,
} from "../components/ui";
import type { ApiKey } from "../types";

type SetupTab = "openai" | "anthropic";

export default function Keys() {
  const toast = useToast();
  const [keys, setKeys] = useState<ApiKey[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [createOpen, setCreateOpen] = useState(false);
  const [name, setName] = useState("");
  const [createBusy, setCreateBusy] = useState(false);
  const [created, setCreated] = useState<ApiKey | null>(null);
  const [deleting, setDeleting] = useState<ApiKey | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const [setupTab, setSetupTab] = useState<SetupTab>("openai");

  const load = async () => {
    const result = await api<{ keys: ApiKey[] }>("/admin/api/keys");
    setKeys(result.keys);
    setError("");
  };

  useEffect(() => {
    let alive = true;
    load()
      .catch((cause) => {
        if (alive) setError(cause instanceof Error ? cause.message : "加载密钥失败");
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, []);

  const create = async () => {
    if (createBusy) return;
    setCreateBusy(true);
    try {
      const result = await post<{ key: ApiKey }>("/admin/api/keys", {
        name: name.trim() || undefined,
      });
      setCreated(result.key);
      setCreateOpen(false);
      setName("");
      toast.success("密钥已创建");
      await load();
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "创建失败");
    } finally {
      setCreateBusy(false);
    }
  };

  const remove = async () => {
    if (!deleting) return;
    setDeleteBusy(true);
    try {
      await del(`/admin/api/keys/${deleting.id}`);
      toast.success("密钥已删除");
      setDeleting(null);
      await load();
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "删除失败");
    } finally {
      setDeleteBusy(false);
    }
  };

  const origin = window.location.origin;
  const totalRequests = keys.reduce((sum, key) => sum + key.request_count, 0);
  const enabled = keys.filter((key) => key.enabled).length;

  const openaiCode = `export OPENAI_BASE_URL="${origin}/v1"
export OPENAI_API_KEY="<管理令牌或新建密钥>"

curl "${origin}/v1/chat/completions" \\
  -H "Authorization: Bearer $OPENAI_API_KEY" \\
  -H "Content-Type: application/json" \\
  -d '{"model":"auto","messages":[{"role":"user","content":"Hello"}]}'`;

  const anthropicCode = `export ANTHROPIC_BASE_URL="${origin}"
export ANTHROPIC_AUTH_TOKEN="<管理令牌或新建密钥>"
export ANTHROPIC_MODEL="auto"

# 支持 x-api-key、/v1/messages 与 /v1/messages/count_tokens`;

  const header = (
    <PageHeader
      eyebrow="Client access"
      title="接入密钥"
      description="为外部客户端签发密钥，并查看兼容协议的接入方式。"
      actions={
        <Button variant="primary" icon="plus" onClick={() => setCreateOpen(true)}>
          新建密钥
        </Button>
      }
    />
  );

  if (loading) {
    return (
      <>
        {header}
        <div className="card card-pad">
          <Skeleton lines={5} />
        </div>
      </>
    );
  }

  return (
    <>
      {header}

      {error ? <ErrorBanner message={error} /> : null}

      <div className="stat-strip">
        <div className="stat-strip-item">
          <span className="stat-strip-icon">
            <Icon name="keys" size={18} />
          </span>
          <span>
            <small>密钥总数</small>
            <strong>{keys.length}</strong>
          </span>
        </div>
        <div className="stat-strip-item">
          <span className="stat-strip-icon is-green">
            <Icon name="shield" size={18} />
          </span>
          <span>
            <small>启用中</small>
            <strong>{enabled}</strong>
          </span>
        </div>
        <div className="stat-strip-item">
          <span className="stat-strip-icon is-blue">
            <Icon name="pulse" size={18} />
          </span>
          <span>
            <small>累计调用</small>
            <strong>{formatNumber(totalRequests)}</strong>
          </span>
        </div>
        <div className="stat-strip-item">
          <span className="stat-strip-icon is-amber">
            <Icon name="server" size={18} />
          </span>
          <span>
            <small>服务端点</small>
            <strong className="stat-strip-endpoint">{origin}</strong>
          </span>
        </div>
      </div>

      <section className="card keys-card">
        <div className="card-head">
          <div>
            <span className="card-kicker">API keys</span>
            <h2>客户端密钥</h2>
            <p>
              客户端通过 <code>Authorization: Bearer &lt;key&gt;</code> 或{" "}
              <code>x-api-key</code> 访问代理。
            </p>
          </div>
        </div>

        {keys.length === 0 ? (
          <EmptyState
            icon="keys"
            title="还没有密钥"
            description="创建一个密钥后，即可让 Cline、Claude Code 或其他 Agent 通过本代理调用模型。"
            action={
              <Button variant="primary" icon="plus" onClick={() => setCreateOpen(true)}>
                新建密钥
              </Button>
            }
          />
        ) : (
          <div className="key-list">
            {keys.map((key) => (
              <div className="key-row" key={key.id}>
                <span className="key-mark">
                  <Icon name="keys" size={19} />
                </span>
                <div className="key-main">
                  <div className="key-title">
                    <h3>{key.name}</h3>
                    {key.enabled ? (
                      <Badge tone="green" dot>
                        启用
                      </Badge>
                    ) : (
                      <Badge tone="neutral">停用</Badge>
                    )}
                  </div>
                  <code className="key-value" title={key.key}>
                    {key.key}
                  </code>
                  <div className="key-meta">
                    <span>创建于 {formatRelative(key.created_at)}</span>
                    <span>最近使用 {formatRelative(key.last_used_at)}</span>
                  </div>
                </div>
                <div className="key-usage">
                  <small>累计调用</small>
                  <strong>{formatNumber(key.request_count)}</strong>
                </div>
                <div className="key-actions">
                  <CopyButton text={key.key} label="复制" />
                  <Button
                    variant="ghost"
                    size="sm"
                    icon="trash"
                    onClick={() => setDeleting(key)}
                    aria-label={`删除密钥 ${key.name}`}
                  >
                    删除
                  </Button>
                </div>
              </div>
            ))}
          </div>
        )}
      </section>

      <section className="card setup-card">
        <div className="setup-head">
          <div>
            <span className="card-kicker">Quick start</span>
            <h2>接入指南</h2>
            <p>选择客户端协议，复制环境变量或请求示例。密钥可使用新建的客户端密钥，也可直接使用管理令牌。</p>
          </div>
          <Segmented
            items={[
              { value: "openai", label: "OpenAI 兼容" },
              { value: "anthropic", label: "Anthropic 兼容" },
            ]}
            value={setupTab}
            onChange={setSetupTab}
            label="选择接入协议"
          />
        </div>

        {setupTab === "openai" ? (
          <div className="setup-body">
            <div className="setup-protocol">
              <span className="setup-protocol-icon">
                <Icon name="terminal" size={20} />
              </span>
              <div>
                <h3>OpenAI 兼容接入</h3>
                <p>
                  适用于 Cline、Continue、OpenAI SDK、LangChain 等。支持{" "}
                  <code>/v1/chat/completions</code>、<code>/v1/models</code> 与 Responses API。
                </p>
              </div>
            </div>
            <CodeBlock code={openaiCode} label="shell · OpenAI" copyLabel="复制配置" />
          </div>
        ) : (
          <div className="setup-body">
            <div className="setup-protocol">
              <span className="setup-protocol-icon">
                <Icon name="code" size={20} />
              </span>
              <div>
                <h3>Anthropic 兼容接入</h3>
                <p>
                  适用于 Claude Code、Anthropic SDK 等。支持 <code>x-api-key</code>，以及{" "}
                  <code>/v1/messages/count_tokens</code>。
                </p>
              </div>
            </div>
            <CodeBlock code={anthropicCode} label="shell · Anthropic" copyLabel="复制配置" />
          </div>
        )}
      </section>

      <Modal
        open={createOpen}
        onClose={() => setCreateOpen(false)}
        title="新建客户端密钥"
        description="为不同客户端使用独立密钥，便于区分调用来源。"
        size="sm"
        footer={
          <>
            <Button onClick={() => setCreateOpen(false)} disabled={createBusy}>
              取消
            </Button>
            <Button variant="primary" loading={createBusy} onClick={create}>
              创建密钥
            </Button>
          </>
        }
      >
        <Field label="名称" hint="例如 claude-code、my-agent，便于之后识别。">
          <input
            value={name}
            data-autofocus
            placeholder="例如：claude-code"
            onChange={(event) => setName(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void create();
            }}
          />
        </Field>
      </Modal>

      <Modal
        open={Boolean(created)}
        onClose={() => setCreated(null)}
        title="密钥已创建"
        description="可以立即复制，稍后也可以在列表中重新查看。"
        size="sm"
        footer={
          <>
            <Button variant="primary" onClick={() => setCreated(null)}>
              完成
            </Button>
          </>
        }
      >
        {created ? (
          <div className="key-reveal">
            <div className="key-reveal-head">
              <span className="key-mark">
                <Icon name="shield" size={20} />
              </span>
              <span>
                <strong>{created.name}</strong>
                <small>客户端密钥</small>
              </span>
            </div>
            <div className="key-reveal-value">
              <code>{created.key}</code>
              <CopyButton text={created.key} label="复制密钥" />
            </div>
            <p className="key-reveal-note">
              把密钥放入客户端的 <code>Authorization</code> 或 <code>x-api-key</code> 请求头即可开始调用。
            </p>
          </div>
        ) : null}
      </Modal>

      <ConfirmDialog
        open={Boolean(deleting)}
        onClose={() => setDeleting(null)}
        title="删除密钥"
        description={
          deleting
            ? `确定删除密钥「${deleting.name}」？使用该密钥的客户端会立即失去访问权限，此操作不可撤销。`
            : ""
        }
        confirmLabel="删除密钥"
        busy={deleteBusy}
        onConfirm={remove}
      />
    </>
  );
}
