import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { api, put } from "../api";
import { Icon, type IconName } from "../components/Icon";
import {
  Badge,
  Button,
  ErrorBanner,
  Field,
  NumberInput,
  PageHeader,
  Skeleton,
  Switch,
  useToast,
} from "../components/ui";
import type { Info, Settings } from "../types";

const STRATEGIES: Array<{
  value: Settings["rotation_strategy"];
  label: string;
  description: string;
  icon: IconName;
}> = [
  {
    value: "round_robin",
    label: "轮询",
    description: "按顺序均匀轮换账号，适合令牌额度相近的账号池。",
    icon: "rotate",
  },
  {
    value: "least_recent",
    label: "最少使用",
    description: "优先选择最久未使用的账号，让流量分布更加均匀。",
    icon: "timer",
  },
  {
    value: "weighted",
    label: "加权随机",
    description: "按账号权重随机选择，权重越高的账号命中概率越大。",
    icon: "zap",
  },
];

export default function SettingsPage({
  info,
  initialSettings,
  onSaved,
}: {
  info: Info;
  initialSettings: Settings | null;
  onSaved?: (settings: Settings) => void;
}) {
  const toast = useToast();
  const [settings, setSettings] = useState<Settings | null>(initialSettings);
  const [baseline, setBaseline] = useState(initialSettings ? JSON.stringify(initialSettings) : "");
  const [loading, setLoading] = useState(!initialSettings);
  const [loadError, setLoadError] = useState("");
  const [saving, setSaving] = useState(false);

  const fetchSettings = async () => {
    const result = await api<{ settings: Settings }>("/admin/api/settings");
    setSettings(result.settings);
    setBaseline(JSON.stringify(result.settings));
    setLoadError("");
    return result.settings;
  };

  useEffect(() => {
    let alive = true;
    fetchSettings()
      .catch((cause) => {
        if (alive) setLoadError(cause instanceof Error ? cause.message : "加载设置失败");
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, []);

  const update = <K extends keyof Settings>(key: K, value: Settings[K]) => {
    setSettings((current) => (current ? { ...current, [key]: value } : current));
  };

  const save = async () => {
    if (!settings) return;
    setSaving(true);
    try {
      const result = await put<{ settings: Settings }>("/admin/api/settings", settings);
      setSettings(result.settings);
      setBaseline(JSON.stringify(result.settings));
      onSaved?.(result.settings);
      toast.success("设置已保存并应用");
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "保存失败");
    } finally {
      setSaving(false);
    }
  };

  const reset = () => {
    if (!baseline) return;
    setSettings(JSON.parse(baseline) as Settings);
  };

  const dirty = Boolean(settings) && JSON.stringify(settings) !== baseline;

  if (loading && !settings) {
    return (
      <>
        <PageHeader
          eyebrow="System"
          title="系统设置"
          description="调整调度策略、故障冷却、自动化任务与访问控制。"
        />
        <div className="card card-pad">
          <Skeleton lines={7} />
        </div>
      </>
    );
  }

  if (!settings) {
    return (
      <>
        <PageHeader
          eyebrow="System"
          title="系统设置"
          description="调整调度策略、故障冷却、自动化任务与访问控制。"
        />
        <div className="card card-pad">
          <ErrorBanner message={loadError || "无法加载设置"} />
          <div className="error-actions">
            <Button
              icon="refresh"
              onClick={() => {
                setLoading(true);
                fetchSettings()
                  .catch((cause) =>
                    setLoadError(cause instanceof Error ? cause.message : "加载设置失败")
                  )
                  .finally(() => setLoading(false));
              }}
            >
              重试
            </Button>
          </div>
        </div>
      </>
    );
  }

  return (
    <>
      <PageHeader
        eyebrow="System"
        title="系统设置"
        description="调整调度策略、故障冷却、自动化任务与访问控制。修改后会立即应用到新请求。"
        actions={
          <Badge tone={dirty ? "amber" : "green"} dot>
            {dirty ? "有未保存的更改" : "已保存"}
          </Badge>
        }
      />

      {loadError ? <ErrorBanner message={loadError} /> : null}

      <div className="settings-stack">
        <section className="card settings-card">
          <div className="card-head">
            <div>
              <span className="card-kicker">Routing</span>
              <h2>调度策略</h2>
              <p>决定一个请求从哪个账号发出，以及失败后如何切换。</p>
            </div>
          </div>

          <div className="strategy-grid" role="radiogroup" aria-label="账号调度策略">
            {STRATEGIES.map((strategy) => {
              const active = settings.rotation_strategy === strategy.value;
              return (
                <button
                  type="button"
                  key={strategy.value}
                  role="radio"
                  aria-checked={active}
                  className={`strategy-option ${active ? "is-active" : ""}`}
                  onClick={() => update("rotation_strategy", strategy.value)}
                >
                  <span className="strategy-icon">
                    <Icon name={strategy.icon} size={19} />
                  </span>
                  <span className="strategy-copy">
                    <strong>
                      {strategy.label}
                      {active ? <Icon name="check" size={15} /> : null}
                    </strong>
                    <small>{strategy.description}</small>
                  </span>
                </button>
              );
            })}
          </div>

          <div className="form-grid settings-form">
            <Field
              label="单请求最多尝试账号数"
              hint="请求失败时最多切换到多少个账号，范围 1–20。"
            >
              <NumberInput
                value={settings.max_retries}
                min={1}
                max={20}
                onChange={(value) => update("max_retries", value)}
              />
            </Field>
            <Field label="默认模型" hint="请求未提供 model 字段时使用，例如 auto。">
              <input
                value={settings.default_model}
                placeholder="auto"
                onChange={(event) => update("default_model", event.target.value)}
              />
            </Field>
          </div>
        </section>

        <section className="card settings-card">
          <div className="card-head">
            <div>
              <span className="card-kicker">Resilience</span>
              <h2>容错与续期</h2>
              <p>控制故障账号的冷却时间，以及令牌和积分的刷新节奏。</p>
            </div>
          </div>

          <div className="form-grid settings-form">
            <Field label="限流冷却（秒）" hint="上游返回 429 时，该账号暂停的时间。">
              <NumberInput
                value={settings.cooldown_secs}
                min={1}
                max={3600}
                onChange={(value) => update("cooldown_secs", value)}
              />
            </Field>
            <Field label="失败冷却（秒）" hint="网络错误或 5xx 时，该账号暂停的时间。">
              <NumberInput
                value={settings.failure_cooldown_secs}
                min={1}
                max={3600}
                onChange={(value) => update("failure_cooldown_secs", value)}
              />
            </Field>
            <Field label="提前刷新令牌（秒）" hint="距离过期还有多久时自动调用刷新接口。">
              <NumberInput
                value={settings.refresh_before_secs}
                min={0}
                max={86400}
                onChange={(value) => update("refresh_before_secs", value)}
              />
            </Field>
            <Field
              label="积分自动刷新间隔（秒）"
              hint="只读查询余额与到期时间，0 表示仅手动刷新。"
            >
              <NumberInput
                value={settings.credits_refresh_interval_secs ?? 1800}
                min={0}
                max={86400}
                onChange={(value) => update("credits_refresh_interval_secs", value)}
              />
            </Field>
          </div>
        </section>

        <section className="card settings-card">
          <div className="card-head">
            <div>
              <span className="card-kicker">Automation</span>
              <h2>自动化与会话</h2>
              <p>让代理跟随桌面端会话，并按需执行每日签到。</p>
            </div>
          </div>

          <div className="switch-stack">
            <div className="settings-toggle">
              <Switch
                checked={settings.sync_local_auth}
                onChange={(checked) => update("sync_local_auth", checked)}
                label="同步本机 WorkBuddy 会话"
                description="每分钟检查一次桌面端是否刷新了令牌，避免两边互相踢下线。"
              />
              <div className="settings-dependent">
                <Field label="本机认证文件" hint="用于导入账号以及同步桌面端刷新后的令牌。">
                  <input
                    value={settings.local_auth_path}
                    onChange={(event) => update("local_auth_path", event.target.value)}
                    spellCheck={false}
                  />
                </Field>
              </div>
            </div>

            <div className="settings-toggle">
              <Switch
                checked={!!settings.checkin_enabled}
                onChange={(checked) => update("checkin_enabled", checked)}
                label="每日自动签到"
                description="默认关闭。开启后对账号池中可用的账号查询并领取每日签到积分，每个账号每天最多一次。"
              />
              <div className="settings-dependent is-inline">
                <Field
                  label="签到检查间隔（秒）"
                  hint="同一账号两次签到检查的最小间隔，默认 1800。"
                >
                  <NumberInput
                    value={settings.checkin_interval_secs ?? 1800}
                    min={60}
                    max={86400}
                    onChange={(value) => update("checkin_interval_secs", value)}
                  />
                </Field>
              </div>
            </div>
          </div>
        </section>

        <section className="card settings-card">
          <div className="card-head">
            <div>
              <span className="card-kicker">Access</span>
              <h2>访问控制</h2>
              <p>决定客户端访问 /v1 接口时是否需要密钥。</p>
            </div>
          </div>

          <div className="switch-stack">
            <Switch
              checked={settings.require_api_key}
              onChange={(checked) => update("require_api_key", checked)}
              label="要求客户端密钥"
              description="关闭后 /v1 接口无需鉴权，仅建议在本机调试时使用。管理令牌始终可以访问全部接口。"
            />
          </div>

          <div className="settings-note">
            <Icon name="info" size={17} />
            <span>
              管理令牌、监听地址与上游地址需通过环境变量或 <code>config.toml</code> 修改，不能在控制台内变更。
            </span>
          </div>
        </section>

        <section className="card settings-card is-soft">
          <div className="card-head">
            <div>
              <span className="card-kicker">Runtime</span>
              <h2>服务信息</h2>
              <p>当前进程的上游与监听地址，仅供查看。</p>
            </div>
          </div>
          <dl className="detail-grid runtime-grid">
            <div>
              <dt>版本</dt>
              <dd>v{info.version}</dd>
            </div>
            <div>
              <dt>监听地址</dt>
              <dd className="mono">{info.bind}</dd>
            </div>
            <div>
              <dt>上游地址</dt>
              <dd className="mono">{info.upstream}</dd>
            </div>
            <div>
              <dt>OpenAI 路径</dt>
              <dd className="mono">{info.endpoints.openai.join(" · ")}</dd>
            </div>
            <div>
              <dt>Anthropic 路径</dt>
              <dd className="mono">{info.endpoints.anthropic.join(" · ")}</dd>
            </div>
            <div>
              <dt>Responses 路径</dt>
              <dd className="mono">{info.endpoints.responses?.join(" · ") || "/v1/responses"}</dd>
            </div>
          </dl>
        </section>
      </div>

      {dirty
        ? createPortal(
            <div className="save-dock" role="status">
              <span className="save-dock-copy">
                <span className="save-dock-dot" />
                有未保存的更改
              </span>
              <div className="save-dock-actions">
                <Button variant="ghost" size="sm" onClick={reset} disabled={saving}>
                  撤销更改
                </Button>
                <Button variant="primary" size="sm" loading={saving} onClick={save}>
                  保存设置
                </Button>
              </div>
            </div>,
            document.body
          )
        : null}
    </>
  );
}
