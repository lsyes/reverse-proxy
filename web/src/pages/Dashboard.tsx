import { useCallback, useEffect, useState } from "react";
import {
  api,
  duration,
  formatCredit,
  formatNumber,
  formatRelative,
  percent,
  post,
} from "../api";
import { humanizeError } from "../errors";
import { ActivityChart } from "../components/charts";
import { Icon } from "../components/Icon";
import {
  Badge,
  Button,
  EmptyState,
  ErrorBanner,
  LinkButton,
  MetricCard,
  PageHeader,
  ProgressBar,
  Skeleton,
  StatusBadge,
  useToast,
} from "../components/ui";
import { usePolling } from "../hooks";
import type { CheckinSummary, CreditsSummary, Info, Overview } from "../types";

export default function Dashboard({ info }: { info: Info }) {
  const toast = useToast();
  const [data, setData] = useState<Overview | null>(null);
  const [checkin, setCheckin] = useState<CheckinSummary | null>(null);
  const [credits, setCredits] = useState<CreditsSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [importing, setImporting] = useState(false);
  const [error, setError] = useState("");

  const load = useCallback(async () => {
    const [overview, checkinResult, creditsResult] = await Promise.all([
      api<Overview>("/admin/api/overview"),
      api<CheckinSummary>("/admin/api/checkin").catch(() => null),
      api<CreditsSummary>("/admin/api/credits").catch(() => null),
    ]);
    setData(overview);
    setCheckin(checkinResult);
    setCredits(creditsResult);
    setError("");
  }, []);

  useEffect(() => {
    let alive = true;
    load()
      .catch((cause) => {
        if (alive) setError(cause instanceof Error ? cause.message : "加载运行数据失败");
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [load]);

  usePolling(
    () =>
      load().catch(() => {
        /* keep the last known snapshot while the service is briefly unreachable */
      }),
    8000,
    Boolean(data)
  );

  const refresh = async () => {
    setRefreshing(true);
    try {
      await load();
      toast.success("运行数据已刷新");
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "刷新失败");
    } finally {
      setRefreshing(false);
    }
  };

  const importLocal = async () => {
    setImporting(true);
    try {
      const result = await post<{ account: { name: string } }>("/admin/api/accounts/import-local");
      toast.success(`已导入账号 ${result.account.name}`);
      await load();
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : "导入失败");
    } finally {
      setImporting(false);
    }
  };

  const header = (
    <PageHeader
      eyebrow="Overview"
      title="运行概览"
      description="实时掌握网关流量、账号池健康与调用质量。"
      actions={
        <>
          <Button variant="ghost" icon="refresh" loading={refreshing} onClick={refresh}>
            刷新
          </Button>
          <LinkButton href="#/accounts" variant="primary" icon="plus">
            管理账号
          </LinkButton>
        </>
      }
    />
  );

  if (!data && loading) {
    return (
      <>
        {header}
        <div className="metric-grid">
          {Array.from({ length: 4 }).map((_, index) => (
            <div className="metric-card" key={index}>
              <Skeleton lines={3} />
            </div>
          ))}
        </div>
        <div className="dashboard-grid">
          <div className="card card-pad">
            <Skeleton lines={6} />
          </div>
          <div className="card card-pad">
            <Skeleton lines={6} />
          </div>
        </div>
      </>
    );
  }

  if (!data) {
    return (
      <>
        {header}
        <div className="card card-pad">
          <ErrorBanner message={error || "加载运行数据失败"} />
          <div className="error-actions">
            <Button icon="refresh" onClick={refresh} loading={refreshing}>
              重新加载
            </Button>
          </div>
        </div>
      </>
    );
  }

  const totals = data.totals;
  const hasRequests = Boolean(totals.requests);
  const successRate = totals.requests ? (totals.successes / totals.requests) * 100 : 0;
  const rateTone = !hasRequests ? "default" : successRate >= 99 ? "green" : successRate >= 95 ? "amber" : "red";
  const avgLatency = totals.requests ? totals.total_latency_ms / totals.requests : 0;
  const activeAccounts = data.accounts.filter((account) => account.status === "active").length;
  const totalAccounts = data.accounts.length;
  const tokens = totals.prompt_tokens + totals.completion_tokens;
  const expiring = credits?.expiring_72h || [];
  const criticalExpiring = expiring.filter((item) => item.level === "critical").length;
  const recent = [...data.recent].reverse().slice(0, 8);
  const accountList = [...data.accounts]
    .sort((a, b) => (b.last_used_at || 0) - (a.last_used_at || 0))
    .slice(0, 5);

  return (
    <>
      {header}

      {error ? <ErrorBanner message={error} /> : null}

      {totalAccounts === 0 ? (
        <section className="setup-banner">
          <span className="setup-icon">
            <Icon name="sparkles" size={22} />
          </span>
          <div className="setup-copy">
            <h2>接入第一个账号</h2>
            <p>
              可以直接扫码或使用手机验证码登录 WorkBuddy，也可以导入本机会话或粘贴访问令牌。接入后，请求会自动在可用账号之间轮换。
            </p>
          </div>
          <div className="setup-actions">
            <LinkButton href="#/accounts" variant="primary" icon="user">
              扫码 / 短信登录
            </LinkButton>
            <Button icon="download" loading={importing} onClick={importLocal}>
              导入本机账号
            </Button>
            <LinkButton href="#/accounts" variant="ghost">
              手动添加
            </LinkButton>
          </div>
        </section>
      ) : null}

      <section className="hero-panel">
        <span className="hero-orb hero-orb-a" aria-hidden="true" />
        <span className="hero-orb hero-orb-b" aria-hidden="true" />
        <div className="hero-copy">
          <span className="hero-kicker">
            <span className="live-pulse" />
            网关运行中
          </span>
          <h2>
            {activeAccounts > 0 ? "通道就绪，流量正在稳定通过。" : "网关已就绪，等待可用账号。"}
          </h2>
          <p>
            当前上游 <code>{info.upstream}</code>，已开放 OpenAI、Anthropic 兼容入口与 Responses API。
          </p>
          <div className="hero-chips">
            <span>
              <Icon name="server" size={14} />
              {info.bind}
            </span>
            <span>
              <Icon name="code" size={14} />
              /v1
            </span>
            <span>
              <Icon name="models" size={14} />
              {data.models_cached} 个模型缓存
            </span>
          </div>
        </div>
        <div className="hero-metrics">
          <div>
            <span>可用账号</span>
            <strong>
              {activeAccounts}
              <small> / {totalAccounts}</small>
            </strong>
          </div>
          <div>
            <span>持续运行</span>
            <strong className="hero-uptime">{duration(data.now - data.started_at)}</strong>
          </div>
        </div>
      </section>

      <div className="metric-grid">
        <MetricCard
          label="请求总量"
          value={formatNumber(totals.requests)}
          note={`成功 ${formatNumber(totals.successes)} · 失败 ${formatNumber(totals.failures)}`}
          icon="logs"
        />
        <MetricCard
          label="成功率"
          value={hasRequests ? percent(successRate) : "—"}
          tone={rateTone}
          note={hasRequests ? "按全部请求统计" : "暂无调用记录"}
          icon="shield"
        >
          <ProgressBar
            value={successRate}
            tone={rateTone === "default" ? "blue" : rateTone}
          />
        </MetricCard>
        <MetricCard
          label="Token 消耗"
          value={formatNumber(tokens)}
          note={`输入 ${formatNumber(totals.prompt_tokens)} · 输出 ${formatNumber(totals.completion_tokens)}`}
          icon="trend"
        />
        <MetricCard
          label="平均延迟"
          value={`${Math.round(avgLatency)} ms`}
          note="包含上游排队时间"
          icon="timer"
        />
      </div>

      <div className="dashboard-grid">
        <section className="card chart-card">
          <div className="card-head">
            <div>
              <span className="card-kicker">Traffic</span>
              <h2>请求活动</h2>
              <p>按时间聚合最近请求，红色部分为失败调用。</p>
            </div>
            <LinkButton href="#/logs" variant="ghost" size="sm" iconRight="arrowRight">
              查看日志
            </LinkButton>
          </div>
          <ActivityChart records={data.recent} />
        </section>

        <section className="card pulse-card">
          <div className="card-head">
            <div>
              <span className="card-kicker">Pulse</span>
              <h2>运营脉搏</h2>
              <p>账号健康、每日签到与积分的即时快照。</p>
            </div>
          </div>

          <div className="pulse-list">
            <div className="pulse-row">
              <span className="pulse-icon">
                <Icon name="accounts" size={18} />
              </span>
              <div className="pulse-copy">
                <div className="pulse-line">
                  <span>账号健康</span>
                  <strong>
                    {activeAccounts} / {totalAccounts}
                  </strong>
                </div>
                <ProgressBar
                  value={totalAccounts ? (activeAccounts / totalAccounts) * 100 : 0}
                  tone={activeAccounts === totalAccounts ? "green" : "amber"}
                />
                <small>冷却或异常 {totalAccounts - activeAccounts} 个</small>
              </div>
            </div>

            <div className="pulse-row">
              <span className="pulse-icon">
                <Icon name="gift" size={18} />
              </span>
              <div className="pulse-copy">
                <div className="pulse-line">
                  <span>今日签到</span>
                  <strong>
                    {checkin ? `${checkin.claimed_today} / ${checkin.eligible_total}` : "—"}
                  </strong>
                </div>
                {checkin ? (
                  <>
                    <ProgressBar
                      value={
                        checkin.eligible_total
                          ? (checkin.claimed_today / checkin.eligible_total) * 100
                          : 0
                      }
                    />
                    <small>
                      {checkin.enabled
                        ? `自动签到已开启 · 累计 +${formatNumber(checkin.credits_today)} credits`
                        : "自动签到未开启，可手动触发"}
                    </small>
                  </>
                ) : (
                  <small>签到统计暂不可用</small>
                )}
              </div>
            </div>

            <div className="pulse-row">
              <span className="pulse-icon">
                <Icon name="coins" size={18} />
              </span>
              <div className="pulse-copy">
                <div className="pulse-line">
                  <span>账号池积分</span>
                  <strong>{credits ? formatCredit(credits.total_left) : "—"}</strong>
                </div>
                <small>
                  {credits
                    ? `不限量账号 ${credits.unlimited_count} 个 · 72h 内到期 ${expiring.length} 条`
                    : "积分统计暂不可用"}
                </small>
              </div>
            </div>
          </div>

          {expiring.length > 0 ? (
            <a className="pulse-alert" href="#/accounts">
              <Icon name={criticalExpiring ? "circleAlert" : "clock"} size={17} />
              <span>
                <strong>{expiring.length} 条额度即将到期</strong>
                <small>{criticalExpiring ? `${criticalExpiring} 条已进入紧急窗口` : "建议尽快使用或确认续期"}</small>
              </span>
              <Icon name="chevronRight" size={16} />
            </a>
          ) : null}
        </section>
      </div>

      <div className="dashboard-grid dashboard-lower">
        <section className="card account-panel">
          <div className="card-head">
            <div>
              <span className="card-kicker">Pool</span>
              <h2>账号池</h2>
              <p>按最近使用顺序展示。</p>
            </div>
            <LinkButton href="#/accounts" variant="ghost" size="sm" iconRight="arrowRight">
              管理账号
            </LinkButton>
          </div>

          {accountList.length === 0 ? (
            <EmptyState
              compact
              icon="accounts"
              title="暂无账号"
              description="扫码 / 短信登录、导入本机会话或手动添加访问令牌。"
            />
          ) : (
            <div className="account-mini-list">
              {accountList.map((account) => {
                const rate = account.stats.requests
                  ? (account.stats.successes / account.stats.requests) * 100
                  : 100;
                const issue = account.last_error ? humanizeError(account.last_error) : "";
                return (
                  <a className="account-mini" href="#/accounts" key={account.id}>
                    <span className={`mini-avatar status-${account.status}`}>
                      {account.name.slice(0, 1).toUpperCase()}
                    </span>
                    <span className="account-mini-copy">
                      <span className="account-mini-title">
                        {account.name}
                        <StatusBadge status={account.status} />
                      </span>
                      <span className="account-mini-sub">
                        {account.stats.requests
                          ? `${formatNumber(account.stats.requests)} 次请求 · 成功率 ${rate.toFixed(0)}%`
                          : "尚未处理请求"}
                      </span>
                    </span>
                    <span className="account-mini-meta">
                      <small>{formatRelative(account.last_used_at)}</small>
                      {issue ? (
                        <span className="mini-error" title={issue}>
                          {issue}
                        </span>
                      ) : (
                        <span className="mini-ok">
                          <Icon name="check" size={13} />
                          正常
                        </span>
                      )}
                    </span>
                  </a>
                );
              })}
            </div>
          )}
        </section>

        <section className="card recent-panel">
          <div className="card-head">
            <div>
              <span className="card-kicker">Requests</span>
              <h2>最近调用</h2>
              <p>保留最近 100 条请求，实时更新。</p>
            </div>
            <Badge tone="green" dot>
              实时
            </Badge>
          </div>

          {recent.length === 0 ? (
            <EmptyState
              compact
              icon="logs"
              title="还没有请求"
              description="通过 /v1/chat/completions 发起一次调用，这里就会出现记录。"
              action={
                <LinkButton href="#/playground" size="sm" variant="secondary" icon="playground">
                  打开调试台
                </LinkButton>
              }
            />
          ) : (
            <div className="table-wrap">
              <table className="compact-table">
                <thead>
                  <tr>
                    <th>时间</th>
                    <th>模型</th>
                    <th>账号</th>
                    <th>状态</th>
                    <th className="align-right">耗时</th>
                  </tr>
                </thead>
                <tbody>
                  {recent.map((record, index) => (
                    <tr key={`${record.at}-${index}`}>
                      <td className="muted-cell">{formatRelative(record.at)}</td>
                      <td>
                        <code className="cell-code">{record.model}</code>
                        {record.stream ? <span className="tiny-tag">stream</span> : null}
                      </td>
                      <td>{record.account_name || <span className="muted-cell">—</span>}</td>
                      <td>
                        {record.ok ? (
                          <Badge tone="green" dot>
                            成功
                          </Badge>
                        ) : (
                          <Badge tone="red" dot>
                            {record.status || "ERR"}
                          </Badge>
                        )}
                      </td>
                      <td className="align-right mono-cell">{record.latency_ms} ms</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>
      </div>
    </>
  );
}
