import { useCallback, useEffect, useMemo, useState } from "react";
import {
  api,
  del,
  formatCredit,
  formatDateTime,
  formatNumber,
  formatRelative,
  initialOf,
  patch,
  post,
} from "../api";
import { humanizeError, isRefreshTokenRevoked } from "../errors";
import { Icon } from "../components/Icon";
import { LoginDialog } from "../components/LoginDialog";
import {
  Badge,
  Button,
  ConfirmDialog,
  Drawer,
  EmptyState,
  ErrorBanner,
  Field,
  Modal,
  NumberInput,
  PageHeader,
  ProgressBar,
  SearchInput,
  Segmented,
  Skeleton,
  StatusBadge,
  useToast,
} from "../components/ui";
import type { Account, CreditGroup } from "../types";

type StatusFilter = "all" | "active" | "cooldown" | "invalid" | "disabled";

const STATUS_FILTERS: Array<{ value: StatusFilter; label: string }> = [
  { value: "all", label: "全部" },
  { value: "active", label: "可用" },
  { value: "cooldown", label: "冷却中" },
  { value: "invalid", label: "已失效" },
  { value: "disabled", label: "已停用" },
];

const CREDIT_KIND_LABELS: Record<string, string> = {
  planBase: "基础额度",
  planBonus: "赠送额度",
  addon: "加量包",
  benefit: "权益额度",
};

interface AddForm {
  name: string;
  uid: string;
  access_token: string;
  refresh_token: string;
  endpoint: string;
  weight: number;
}

const EMPTY_ADD: AddForm = {
  name: "",
  uid: "",
  access_token: "",
  refresh_token: "",
  endpoint: "",
  weight: 1,
};

interface EditForm {
  name: string;
  weight: number;
  endpoint: string;
  access_token: string;
  refresh_token: string;
}

function usageRate(account: Account) {
  if (!account.stats.requests) return 100;
  return (account.stats.successes / account.stats.requests) * 100;
}

function creditPercent(account: Account) {
  if (account.credits_unlimited) return 100;
  const total = Number(account.credits_total);
  const left = Number(account.credits_left);
  if (!Number.isFinite(total) || total <= 0 || !Number.isFinite(left)) return 0;
  return (left / total) * 100;
}

function groupPercent(group: CreditGroup) {
  const total = Number(group.total);
  const left = Number(group.left);
  if (!Number.isFinite(total) || total <= 0 || !Number.isFinite(left)) return 0;
  return (left / total) * 100;
}

function expiryText(account: Account) {
  if (!account.expires_at) return "未知";
  if (account.expires_at < Date.now()) return "已过期";
  return formatRelative(account.expires_at);
}

function checkinText(account: Account) {
  if (account.checkin_checked_in) {
    return account.checkin_last_streak ? `已签 · 连续 ${account.checkin_last_streak} 天` : "已签";
  }
  if (account.checkin_skip_reason) return "已跳过";
  return "待签到";
}

function accountIssue(account: Account): string {
  const raw =
    account.invalid && account.credits_error
      ? account.credits_error
      : account.last_error || account.credits_error || account.checkin_last_error;
  return raw ? humanizeError(raw) : "";
}

export default function Accounts() {
  const toast = useToast();
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState("");
  const [importing, setImporting] = useState(false);
  const [loginOpen, setLoginOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<StatusFilter>("all");
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const [addOpen, setAddOpen] = useState(false);
  const [addForm, setAddForm] = useState<AddForm>(EMPTY_ADD);
  const [addError, setAddError] = useState("");
  const [addBusy, setAddBusy] = useState(false);

  const [editing, setEditing] = useState<Account | null>(null);
  const [editForm, setEditForm] = useState<EditForm>({
    name: "",
    weight: 1,
    endpoint: "",
    access_token: "",
    refresh_token: "",
  });
  const [editBusy, setEditBusy] = useState(false);
  const [editError, setEditError] = useState("");

  const [deleting, setDeleting] = useState<Account | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);

  const fetchAccounts = useCallback(async () => {
    const result = await api<{ accounts: Account[] }>("/admin/api/accounts");
    setAccounts(result.accounts);
    setError("");
    return result.accounts;
  }, []);

  useEffect(() => {
    let alive = true;
    fetchAccounts()
      .catch((cause) => {
        if (alive) setError(cause instanceof Error ? cause.message : "加载账号池失败");
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [fetchAccounts]);

  const selected = accounts.find((account) => account.id === selectedId) || null;

  const counts = useMemo(() => {
    const base: Record<StatusFilter, number> = {
      all: accounts.length,
      active: 0,
      cooldown: 0,
      invalid: 0,
      disabled: 0,
    };
    accounts.forEach((account) => {
      base[account.status] += 1;
    });
    return base;
  }, [accounts]);

  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase();
    return accounts.filter((account) => {
      if (filter !== "all" && account.status !== filter) return false;
      if (!needle) return true;
      return [account.name, account.uid, account.masked_token, account.endpoint || ""].some((value) =>
        value.toLowerCase().includes(needle)
      );
    });
  }, [accounts, filter, query]);

  const runAction = async (key: string, message: string, action: () => Promise<unknown>) => {
    setBusy(key);
    try {
      await action();
      toast.success(message);
      await fetchAccounts();
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "操作失败");
    } finally {
      setBusy("");
    }
  };

  const testConnection = async (account: Account) => {
    const key = `test:${account.id}`;
    setBusy(key);
    try {
      const result = await post<{ latency_ms: number }>(`/admin/api/accounts/${account.id}/test`);
      toast.success(`连通正常，首包 ${result.latency_ms} ms`);
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "连通测试失败");
    } finally {
      setBusy("");
    }
  };

  const importLocal = async () => {
    setImporting(true);
    try {
      const result = await post<{ account: Account }>("/admin/api/accounts/import-local");
      toast.success(`已导入账号 ${result.account.name}`);
      await fetchAccounts();
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "导入失败");
    } finally {
      setImporting(false);
    }
  };

  const handleLoginDone = useCallback(
    async (account: { name: string }) => {
      setLoginOpen(false);
      toast.success(`已登录并添加账号 ${account.name}`);
      try {
        await fetchAccounts();
      } catch (cause) {
        toast.error(cause instanceof Error ? cause.message : "刷新账号池失败");
      }
    },
    [fetchAccounts, toast]
  );

  const openAdd = () => {
    setAddForm(EMPTY_ADD);
    setAddError("");
    setAddOpen(true);
  };

  const addAccount = async () => {
    if (!addForm.access_token.trim()) {
      setAddError("请填写 Access Token。");
      return;
    }
    setAddBusy(true);
    setAddError("");
    try {
      await post("/admin/api/accounts", {
        name: addForm.name.trim() || undefined,
        access_token: addForm.access_token.trim(),
        refresh_token: addForm.refresh_token.trim() || undefined,
        uid: addForm.uid.trim() || undefined,
        endpoint: addForm.endpoint.trim() || undefined,
        weight: addForm.weight || 1,
      });
      setAddOpen(false);
      setAddForm(EMPTY_ADD);
      toast.success("账号已添加");
      await fetchAccounts();
    } catch (cause) {
      setAddError(cause instanceof Error ? cause.message : "添加失败");
    } finally {
      setAddBusy(false);
    }
  };

  const openEdit = (account: Account) => {
    setSelectedId(null);
    setEditing(account);
    setEditForm({
      name: account.name,
      weight: account.weight || 1,
      endpoint: account.endpoint || "",
      access_token: "",
      refresh_token: "",
    });
    setEditError("");
  };

  const saveEdit = async () => {
    if (!editing) return;
    setEditBusy(true);
    setEditError("");
    try {
      await patch(`/admin/api/accounts/${editing.id}`, {
        name: editForm.name.trim() || editing.name,
        weight: editForm.weight || 1,
        endpoint: editForm.endpoint.trim() || undefined,
        access_token: editForm.access_token.trim() || undefined,
        refresh_token: editForm.refresh_token.trim() || undefined,
      });
      setEditing(null);
      toast.success("账号信息已更新");
      await fetchAccounts();
    } catch (cause) {
      setEditError(cause instanceof Error ? cause.message : "保存失败");
    } finally {
      setEditBusy(false);
    }
  };

  const deleteAccount = async () => {
    if (!deleting) return;
    setDeleteBusy(true);
    try {
      await del(`/admin/api/accounts/${deleting.id}`);
      toast.success(`账号「${deleting.name}」已删除`);
      setDeleting(null);
      setSelectedId(null);
      await fetchAccounts();
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "删除失败");
    } finally {
      setDeleteBusy(false);
    }
  };

  const activeCount = counts.active;
  const issues = counts.cooldown + counts.invalid;
  const refreshable = accounts.filter((account) => account.has_refresh_token).length;
  const invalidAccounts = accounts.filter((account) => account.status === "invalid");
  const hasRevokedToken = invalidAccounts.some((account) =>
    isRefreshTokenRevoked(account.credits_error || account.last_error)
  );

  const header = (
    <PageHeader
      eyebrow="Account routing"
      title="账号池"
      description="管理 WorkBuddy 账号，控制令牌刷新、积分与调度优先级。"
      actions={
        <>
          <Button variant="primary" icon="user" onClick={() => setLoginOpen(true)}>
            扫码 / 短信登录
          </Button>
          <Button variant="secondary" icon="plus" onClick={openAdd}>
            添加账号
          </Button>
          <Button variant="ghost" icon="download" loading={importing} onClick={importLocal}>
            {importing ? "导入中…" : "导入本机账号"}
          </Button>
        </>
      }
    />
  );

  if (loading) {
    return (
      <>
        {header}
        <div className="account-grid">
          {Array.from({ length: 4 }).map((_, index) => (
            <div className="card card-pad" key={index}>
              <Skeleton lines={5} />
            </div>
          ))}
        </div>
      </>
    );
  }

  return (
    <>
      {header}

      {error ? <ErrorBanner message={error} /> : null}

      {invalidAccounts.length > 0 ? (
        <section className="attention-banner" role="alert">
          <span className="attention-icon">
            <Icon name="circleAlert" size={20} />
          </span>
          <div className="attention-copy">
            <strong>{invalidAccounts.length} 个账号需要重新授权</strong>
            <p>
              {hasRevokedToken
                ? "WorkBuddy 刷新令牌已失效（refresh token revoked）。请重新登录（扫码 / 短信登录，或在桌面端重新登录后导入本机账号），同一份旧令牌重复导入无法恢复。"
                : "上游拒绝了账号访问令牌。请重新登录（扫码 / 短信登录，或重新导入本机账号），或用新的访问令牌编辑账号。"}
            </p>
          </div>
          <Button variant="secondary" size="sm" onClick={() => setFilter("invalid")}>
            只看失效账号
          </Button>
        </section>
      ) : null}

      <div className="stat-strip">
        <div className="stat-strip-item">
          <span className="stat-strip-icon">
            <Icon name="accounts" size={18} />
          </span>
          <span>
            <small>账号总数</small>
            <strong>{accounts.length}</strong>
          </span>
        </div>
        <div className="stat-strip-item">
          <span className="stat-strip-icon is-green">
            <Icon name="circleCheck" size={18} />
          </span>
          <span>
            <small>当前可用</small>
            <strong>{activeCount}</strong>
          </span>
        </div>
        <div className="stat-strip-item">
          <span className="stat-strip-icon is-blue">
            <Icon name="rotate" size={18} />
          </span>
          <span>
            <small>自动续期</small>
            <strong>{refreshable}</strong>
          </span>
        </div>
        <div className="stat-strip-item">
          <span className={`stat-strip-icon ${issues ? "is-amber" : ""}`.trim()}>
            <Icon name="circleAlert" size={18} />
          </span>
          <span>
            <small>需要关注</small>
            <strong>{issues + counts.disabled}</strong>
          </span>
        </div>
      </div>

      <div className="list-toolbar">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索账号名称、UID 或令牌…"
          label="搜索账号"
        />
        <Segmented
          items={STATUS_FILTERS.map((item) => ({
            ...item,
            label: item.label,
            count: counts[item.value],
          }))}
          value={filter}
          onChange={setFilter}
          label="按状态筛选账号"
        />
        <span className="toolbar-count">
          显示 {filtered.length} / {accounts.length}
        </span>
      </div>

      {accounts.length === 0 ? (
        <div className="card">
          <EmptyState
            icon="accounts"
            title="账号池为空"
            description="导入本机 WorkBuddy 会话，或粘贴访问令牌手动添加。请求会按调度策略在账号间自动轮换。"
            action={
              <>
                <Button variant="primary" icon="user" onClick={() => setLoginOpen(true)}>
                  扫码 / 短信登录
                </Button>
                <Button icon="download" loading={importing} onClick={importLocal}>
                  导入本机账号
                </Button>
                <Button icon="plus" onClick={openAdd}>
                  手动添加
                </Button>
              </>
            }
          />
        </div>
      ) : filtered.length === 0 ? (
        <div className="card">
          <EmptyState
            compact
            icon="search"
            title="没有匹配的账号"
            description="尝试调整搜索词或状态筛选。"
            action={
              <Button
                size="sm"
                onClick={() => {
                  setQuery("");
                  setFilter("all");
                }}
              >
                清空筛选
              </Button>
            }
          />
        </div>
      ) : (
        <div className="account-grid">
          {filtered.map((account) => {
            const rate = usageRate(account);
            const issue = accountIssue(account);
            const expiring = (account.credits_groups || []).some((group) => group.expiry_level);
            const critical = (account.credits_groups || []).some(
              (group) => group.expiry_level === "critical"
            );
            return (
              <article className="account-card" key={account.id}>
                <div className="account-card-head">
                  <span className={`account-avatar status-${account.status}`}>
                    {initialOf(account.name)}
                    <i />
                  </span>
                  <div className="account-card-title">
                    <h3>{account.name}</h3>
                    <span className="mono">{account.uid || "未识别 UID"}</span>
                  </div>
                  <StatusBadge status={account.status} />
                </div>

                <div className="account-card-balance">
                  <div>
                    <small>可用积分</small>
                    <strong>
                      {account.credits_unlimited ? (
                        "不限量"
                      ) : account.credits_left ? (
                        formatCredit(account.credits_left)
                      ) : (
                        "—"
                      )}
                    </strong>
                    {expiring ? (
                      <Badge tone={critical ? "red" : "amber"}>
                        {critical ? "紧急到期" : "临期"}
                      </Badge>
                    ) : null}
                    {account.credits_stale ? <Badge tone="amber">数据过期</Badge> : null}
                  </div>
                  <div className="account-card-rate">
                    <small>成功率</small>
                    <strong>{account.stats.requests ? `${rate.toFixed(0)}%` : "—"}</strong>
                  </div>
                </div>
                <ProgressBar
                  value={creditPercent(account)}
                  tone={critical ? "red" : expiring ? "amber" : "green"}
                />

                <div className="account-facts">
                  <div>
                    <Icon name="clock" size={15} />
                    <span>令牌有效期</span>
                    <strong>{expiryText(account)}</strong>
                  </div>
                  <div>
                    <Icon name="gift" size={15} />
                    <span>签到</span>
                    <strong>{checkinText(account)}</strong>
                  </div>
                  <div>
                    <Icon name="logs" size={15} />
                    <span>最近使用</span>
                    <strong>{formatRelative(account.last_used_at)}</strong>
                  </div>
                </div>

                {issue ? (
                  <div className="account-card-error" title={issue}>
                    <Icon name="warning" size={15} />
                    <span>{issue}</span>
                  </div>
                ) : null}

                <div className="account-card-foot">
                  <span className="account-token mono" title={account.masked_token}>
                    <Icon name="keys" size={14} />
                    {account.masked_token}
                  </span>
                  <div className="account-card-actions">
                    <Button
                      size="sm"
                      variant="ghost"
                      icon="plug"
                      loading={busy === `test:${account.id}`}
                      onClick={() => testConnection(account)}
                    >
                      测试
                    </Button>
                    <Button size="sm" variant="secondary" onClick={() => setSelectedId(account.id)}>
                      详情
                    </Button>
                  </div>
                </div>
              </article>
            );
          })}
        </div>
      )}

      <aside className="collection-note">
        <span className="collection-note-icon">
          <Icon name="info" size={17} />
        </span>
        <div>
          <strong>令牌从哪里来？</strong>
          <p>
            可以直接在代理里扫码或使用手机验证码登录 WorkBuddy；也可以导入 WorkBuddy 桌面端的本机会话，或把其他设备登录后的
            accessToken / refreshToken 添加到这里。
          </p>
          <code>~/.local/share/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info</code>
        </div>
      </aside>

      <LoginDialog
        open={loginOpen}
        onClose={() => setLoginOpen(false)}
        onDone={handleLoginDone}
      />

      <Drawer
        open={Boolean(selected)}
        onClose={() => setSelectedId(null)}
        title={selected?.name || "账号详情"}
        description={
          selected ? (
            <span className="drawer-description">
              <StatusBadge status={selected.status} />
              <span className="mono">{selected.uid || "未识别 UID"}</span>
              <span>{selected.endpoint || "使用全局上游"}</span>
            </span>
          ) : undefined
        }
        size="lg"
        footer={
          selected ? (
            <>
              <Button
                variant="danger"
                icon="trash"
                onClick={() => {
                  setSelectedId(null);
                  setDeleting(selected);
                }}
              >
                删除账号
              </Button>
              <span className="footer-spacer" />
              <Button variant="ghost" icon="edit" onClick={() => openEdit(selected)}>
                编辑信息
              </Button>
              <Button variant="secondary" onClick={() => setSelectedId(null)}>
                关闭
              </Button>
            </>
          ) : undefined
        }
      >
        {selected ? (
          <div className="account-detail">
            <div className="detail-identity">
              <span className={`account-avatar is-large status-${selected.status}`}>
                {initialOf(selected.name)}
                <i />
              </span>
              <div>
                <span className="detail-identity-label">账号状态</span>
                <strong>{selected.name}</strong>
                <span className="mono">{selected.masked_token}</span>
              </div>
              <span className="detail-weight">
                <small>权重</small>
                <strong>{selected.weight}</strong>
              </span>
            </div>

            {accountIssue(selected) && (selected.invalid || selected.last_error) ? (
              <div className={`account-alert ${selected.invalid ? "is-blocking" : ""}`.trim()} role="alert">
                <span className="account-alert-icon">
                  <Icon name="circleAlert" size={19} />
                </span>
                <div>
                  <strong>{selected.invalid ? "账号需要重新授权" : "最近一次调用异常"}</strong>
                  <p>{accountIssue(selected)}</p>
                </div>
              </div>
            ) : null}

            <section className="detail-section">
              <div className="detail-section-head">
                <h3>快捷操作</h3>
                <span>变更会立即应用并写入本地状态。</span>
              </div>
              <div className="action-grid">
                <Button
                  size="sm"
                  icon="plug"
                  loading={busy === `test:${selected.id}`}
                  onClick={() => testConnection(selected)}
                >
                  测试连通
                </Button>
                <Button
                  size="sm"
                  icon="rotate"
                  loading={busy === `refresh:${selected.id}`}
                  disabled={!selected.has_refresh_token}
                  onClick={() =>
                    runAction(`refresh:${selected.id}`, "令牌已刷新", () =>
                      post(`/admin/api/accounts/${selected.id}/refresh`)
                    )
                  }
                >
                  刷新令牌
                </Button>
                <Button
                  size="sm"
                  icon="gift"
                  loading={busy === `checkin:${selected.id}`}
                  disabled={!selected.enabled || selected.invalid}
                  onClick={() =>
                    runAction(`checkin:${selected.id}`, "签到已触发", () =>
                      post(`/admin/api/accounts/${selected.id}/checkin`)
                    )
                  }
                >
                  立即签到
                </Button>
                <Button
                  size="sm"
                  icon="coins"
                  loading={busy === `credits:${selected.id}`}
                  disabled={!selected.enabled || selected.invalid}
                  onClick={() =>
                    runAction(`credits:${selected.id}`, "积分已刷新", () =>
                      post(`/admin/api/accounts/${selected.id}/credits/refresh`)
                    )
                  }
                >
                  刷新积分
                </Button>
                <Button
                  size="sm"
                  variant={selected.enabled ? "ghost" : "secondary"}
                  icon="power"
                  loading={busy === `toggle:${selected.id}`}
                  onClick={() =>
                    runAction(
                      `toggle:${selected.id}`,
                      selected.enabled ? "账号已停用" : "账号已启用",
                      () => patch(`/admin/api/accounts/${selected.id}`, { enabled: !selected.enabled })
                    )
                  }
                >
                  {selected.enabled ? "停用账号" : "启用账号"}
                </Button>
              </div>
              {!selected.has_refresh_token ? (
                <p className="detail-hint">此账号未配置 Refresh Token，无法自动续期或手动刷新令牌。</p>
              ) : null}
            </section>

            <section className="detail-section">
              <div className="detail-section-head">
                <h3>令牌与会话</h3>
                <span>令牌仅保存在本地状态文件中。</span>
              </div>
              <dl className="detail-grid">
                <div>
                  <dt>Access Token</dt>
                  <dd className="mono">{selected.masked_token}</dd>
                </div>
                <div>
                  <dt>自动刷新</dt>
                  <dd>{selected.has_refresh_token ? "已配置 Refresh Token" : "未配置"}</dd>
                </div>
                <div>
                  <dt>Access Token 有效期</dt>
                  <dd>
                    {selected.expires_at ? formatDateTime(selected.expires_at) : "未知"}
                    <small>{expiryText(selected)}</small>
                  </dd>
                </div>
                <div>
                  <dt>Refresh Token 有效期</dt>
                  <dd>
                    {selected.refresh_expires_at
                      ? formatDateTime(selected.refresh_expires_at)
                      : "未提供"}
                  </dd>
                </div>
                <div>
                  <dt>最近刷新</dt>
                  <dd>{formatRelative(selected.last_refresh_at)}</dd>
                </div>
                <div>
                  <dt>创建时间</dt>
                  <dd>{formatDateTime(selected.created_at)}</dd>
                </div>
              </dl>
            </section>

            <section className="detail-section">
              <div className="detail-section-head">
                <h3>额度与积分</h3>
                <span>
                  {selected.credits_edition || "WorkBuddy"} ·{" "}
                  {selected.credits_checked_at
                    ? `更新于 ${formatRelative(selected.credits_checked_at)}`
                    : "尚未查询"}
                </span>
              </div>
              <div className="balance-panel">
                <div>
                  <small>剩余积分</small>
                  <strong>
                    {selected.credits_unlimited
                      ? "不限量"
                      : selected.credits_left
                      ? formatCredit(selected.credits_left)
                      : "—"}
                  </strong>
                </div>
                <div>
                  <small>总额度</small>
                  <strong>
                    {selected.credits_unlimited
                      ? "不限量"
                      : selected.credits_total
                      ? formatCredit(selected.credits_total)
                      : "—"}
                  </strong>
                </div>
                <div>
                  <small>已使用</small>
                  <strong>
                    {selected.credits_used ? formatCredit(selected.credits_used) : "—"}
                  </strong>
                </div>
              </div>
              {selected.credits_error && !selected.invalid ? (
                <ErrorBanner message={humanizeError(selected.credits_error)} />
              ) : null}
              {(selected.credits_groups || []).length > 0 ? (
                <div className="credit-groups">
                  {(selected.credits_groups || []).map((group, index) => {
                    const expireAt = group.nearest_usable_expire_at || group.nearest_expire_at;
                    return (
                      <div className="credit-group" key={`${group.kind}-${index}`}>
                        <div className="credit-group-head">
                          <span>
                            <strong>{CREDIT_KIND_LABELS[group.kind] || group.kind}</strong>
                            {group.expiry_level ? (
                              <Badge tone={group.expiry_level === "critical" ? "red" : "amber"}>
                                {group.expiry_level === "critical" ? "紧急到期" : "临期"}
                              </Badge>
                            ) : null}
                            {group.is_trial_plan_base ? <Badge tone="blue">试用</Badge> : null}
                          </span>
                          <span className="mono">
                            {formatCredit(group.left)} / {formatCredit(group.total)}
                          </span>
                        </div>
                        <ProgressBar
                          value={groupPercent(group)}
                          tone={group.expiry_level === "critical" ? "red" : group.expiry_level ? "amber" : "green"}
                        />
                        <small>
                          {expireAt
                            ? `到期时间 ${formatDateTime(expireAt)}（${formatRelative(expireAt)}）`
                            : "无固定到期时间"}
                        </small>
                      </div>
                    );
                  })}
                </div>
              ) : (
                <p className="detail-empty">暂无分项额度信息，可点击“刷新积分”重新查询。</p>
              )}
            </section>

            <section className="detail-section">
              <div className="detail-section-head">
                <h3>签到</h3>
                <span>{selected.checkin_last_date || "尚未签到"}</span>
              </div>
              <dl className="detail-grid">
                <div>
                  <dt>签到状态</dt>
                  <dd>{checkinText(selected)}</dd>
                </div>
                <div>
                  <dt>最近签到</dt>
                  <dd>{formatRelative(selected.checkin_last_at)}</dd>
                </div>
                <div>
                  <dt>最近领取</dt>
                  <dd>
                    {selected.checkin_last_credit !== null && selected.checkin_last_credit !== undefined
                      ? `+${selected.checkin_last_credit} credits`
                      : "—"}
                  </dd>
                </div>
                <div>
                  <dt>连续签到</dt>
                  <dd>
                    {selected.checkin_last_streak ? `${selected.checkin_last_streak} 天` : "—"}
                  </dd>
                </div>
              </dl>
              {selected.checkin_skip_reason ? (
                <p className="detail-hint">跳过原因：{selected.checkin_skip_reason}</p>
              ) : null}
              {selected.checkin_last_error ? (
                <ErrorBanner message={humanizeError(selected.checkin_last_error)} />
              ) : null}
            </section>

            <section className="detail-section">
              <div className="detail-section-head">
                <h3>调用统计</h3>
                <span>自服务启动以来的累计值。</span>
              </div>
              <div className="usage-grid">
                <div>
                  <small>请求</small>
                  <strong>{formatNumber(selected.stats.requests)}</strong>
                </div>
                <div>
                  <small>成功</small>
                  <strong>{formatNumber(selected.stats.successes)}</strong>
                </div>
                <div>
                  <small>失败</small>
                  <strong>{formatNumber(selected.stats.failures)}</strong>
                </div>
                <div>
                  <small>成功率</small>
                  <strong>{selected.stats.requests ? `${usageRate(selected).toFixed(1)}%` : "—"}</strong>
                </div>
                <div>
                  <small>Token 总量</small>
                  <strong>
                    {formatNumber(selected.stats.prompt_tokens + selected.stats.completion_tokens)}
                  </strong>
                </div>
                <div>
                  <small>平均延迟</small>
                  <strong>
                    {selected.stats.requests
                      ? `${Math.round(selected.stats.total_latency_ms / selected.stats.requests)} ms`
                      : "—"}
                  </strong>
                </div>
              </div>
            </section>
          </div>
        ) : null}
      </Drawer>

      <Modal
        open={addOpen}
        onClose={() => setAddOpen(false)}
        title="添加 WorkBuddy 账号"
        description="令牌会直接写入本地状态文件，不会发送给其他服务。"
        size="lg"
        footer={
          <>
            <Button onClick={() => setAddOpen(false)} disabled={addBusy}>
              取消
            </Button>
            <Button variant="primary" loading={addBusy} onClick={addAccount}>
              添加账号
            </Button>
          </>
        }
      >
        <div className="form-grid">
          <Field label="显示名称">
            <input
              value={addForm.name}
              placeholder="例如：主账号 / 备用账号"
              data-autofocus
              onChange={(event) => setAddForm({ ...addForm, name: event.target.value })}
            />
          </Field>
          <Field label="UID" optional hint="留空时会尝试从 JWT 中解析。">
            <input
              value={addForm.uid}
              placeholder="WorkBuddy UID"
              onChange={(event) => setAddForm({ ...addForm, uid: event.target.value })}
            />
          </Field>
          <Field
            label="Access Token"
            className="span-2"
            hint="支持直接粘贴，也支持带 Bearer 前缀。"
          >
            <textarea
              rows={4}
              value={addForm.access_token}
              placeholder="粘贴 accessToken"
              onChange={(event) => setAddForm({ ...addForm, access_token: event.target.value })}
            />
          </Field>
          <Field
            label="Refresh Token"
            className="span-2"
            optional
            hint="强烈建议填写，用于自动续期。"
          >
            <textarea
              rows={3}
              value={addForm.refresh_token}
              placeholder="粘贴 refreshToken"
              onChange={(event) => setAddForm({ ...addForm, refresh_token: event.target.value })}
            />
          </Field>
          <Field label="自定义上游地址" optional hint="留空时使用全局配置。">
            <input
              value={addForm.endpoint}
              placeholder="https://..."
              onChange={(event) => setAddForm({ ...addForm, endpoint: event.target.value })}
            />
          </Field>
          <Field label="调度权重" hint="仅在加权随机策略下生效。">
            <NumberInput
              value={addForm.weight}
              min={1}
              onChange={(value) => setAddForm({ ...addForm, weight: value })}
            />
          </Field>
        </div>
        {addError ? <ErrorBanner message={addError} /> : null}
      </Modal>

      <Modal
        open={Boolean(editing)}
        onClose={() => setEditing(null)}
        title="编辑账号"
        description={editing ? `UID ${editing.uid || "未知"} · 更新后立即生效` : undefined}
        size="md"
        footer={
          <>
            <Button onClick={() => setEditing(null)} disabled={editBusy}>
              取消
            </Button>
            <Button variant="primary" loading={editBusy} onClick={saveEdit}>
              保存更改
            </Button>
          </>
        }
      >
        <div className="form-grid">
          <Field label="显示名称" className="span-2">
            <input
              value={editForm.name}
              data-autofocus
              onChange={(event) => setEditForm({ ...editForm, name: event.target.value })}
            />
          </Field>
          <Field label="调度权重">
            <NumberInput
              value={editForm.weight}
              min={1}
              onChange={(value) => setEditForm({ ...editForm, weight: value })}
            />
          </Field>
          <Field label="自定义上游地址" optional>
            <input
              value={editForm.endpoint}
              placeholder="使用全局上游"
              onChange={(event) => setEditForm({ ...editForm, endpoint: event.target.value })}
            />
          </Field>
          <Field
            label="替换 Access Token"
            className="span-2"
            optional
            hint="留空则保持现有令牌不变。"
          >
            <textarea
              rows={3}
              value={editForm.access_token}
              placeholder="粘贴新的 accessToken"
              onChange={(event) =>
                setEditForm({ ...editForm, access_token: event.target.value })
              }
            />
          </Field>
          <Field
            label="替换 Refresh Token"
            className="span-2"
            optional
            hint="填写后会同时更新自动续期凭据。"
          >
            <textarea
              rows={2}
              value={editForm.refresh_token}
              placeholder="粘贴新的 refreshToken"
              onChange={(event) =>
                setEditForm({ ...editForm, refresh_token: event.target.value })
              }
            />
          </Field>
        </div>
        {editError ? <ErrorBanner message={editError} /> : null}
      </Modal>

      <ConfirmDialog
        open={Boolean(deleting)}
        onClose={() => setDeleting(null)}
        title="删除账号"
        description={
          deleting
            ? `确定删除账号「${deleting.name}」？此操作不可撤销，正在使用该账号的请求会自动改走其他账号。`
            : ""
        }
        confirmLabel="删除账号"
        busy={deleteBusy}
        onConfirm={deleteAccount}
      />
    </>
  );
}
