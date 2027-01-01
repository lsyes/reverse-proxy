import { useCallback, useEffect, useMemo, useState } from "react";
import {
  api,
  formatDateTime,
  formatNumber,
  formatRelative,
  percent,
} from "../api";
import { humanizeError } from "../errors";
import { Icon } from "../components/Icon";
import {
  Badge,
  Button,
  Drawer,
  EmptyState,
  ErrorBanner,
  IconButton,
  MetricCard,
  PageHeader,
  ProgressBar,
  SearchInput,
  Segmented,
  Skeleton,
  Switch,
  useToast,
} from "../components/ui";
import { usePolling } from "../hooks";
import type { LogsResponse, RequestRecord } from "../types";

type Filter = "all" | "ok" | "failed";

export default function Logs() {
  const toast = useToast();
  const [data, setData] = useState<LogsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [query, setQuery] = useState("");
  const [auto, setAuto] = useState(true);
  const [selected, setSelected] = useState<RequestRecord | null>(null);

  const load = useCallback(async (quiet = false) => {
    if (!quiet) setRefreshing(true);
    try {
      const result = await api<LogsResponse>("/admin/api/logs");
      setData(result);
      setError("");
    } catch (cause) {
      if (!quiet) setError(cause instanceof Error ? cause.message : "加载日志失败");
      throw cause;
    } finally {
      if (!quiet) setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    let alive = true;
    load()
      .catch((cause) => {
        if (alive) setError(cause instanceof Error ? cause.message : "加载日志失败");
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
      load(true).catch(() => {
        /* keep the last snapshot when a poll fails */
      }),
    5000,
    auto
  );

  const rows = useMemo(() => {
    const needle = query.trim().toLowerCase();
    return [...(data?.recent ?? [])]
      .reverse()
      .filter((record) => (filter === "all" ? true : filter === "ok" ? record.ok : !record.ok))
      .filter((record) => {
        if (!needle) return true;
        return [
          record.model,
          record.account_name,
          record.account_id,
          record.error || "",
          record.error ? humanizeError(record.error) : "",
        ].some((value) => value.toLowerCase().includes(needle));
      });
  }, [data, filter, query]);

  const totals = data?.totals;
  const hasRequests = Boolean(totals?.requests);
  const successRate = totals?.requests ? (totals.successes / totals.requests) * 100 : 0;
  const rateTone = !hasRequests ? "default" : successRate >= 99 ? "green" : successRate >= 95 ? "amber" : "red";
  const average = totals?.requests ? totals.total_latency_ms / totals.requests : 0;
  const recent = data?.recent ?? [];
  const counts = {
    all: recent.length,
    ok: recent.filter((record) => record.ok).length,
    failed: recent.filter((record) => !record.ok).length,
  };

  const header = (
    <PageHeader
      eyebrow="Observability"
      title="调用日志"
      description="查看最近的请求表现，快速定位延迟、错误与账号切换。"
      actions={
        <>
          <Switch compact checked={auto} onChange={setAuto} label="自动刷新" />
          <Button
            variant="ghost"
            icon="refresh"
            loading={refreshing}
            onClick={() => {
              void load()
                .then(() => toast.success("日志已刷新"))
                .catch(() => undefined);
            }}
          >
            刷新
          </Button>
        </>
      }
    />
  );

  if (loading) {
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
        <div className="card card-pad">
          <Skeleton lines={7} />
        </div>
      </>
    );
  }

  return (
    <>
      {header}

      <div className="metric-grid">
        <MetricCard
          label="总请求"
          value={formatNumber(totals?.requests ?? 0)}
          note="自服务启动以来"
          icon="pulse"
        />
        <MetricCard
          label="成功率"
          value={hasRequests ? percent(successRate) : "—"}
          tone={rateTone}
          note={hasRequests ? `失败 ${formatNumber(totals?.failures ?? 0)} 次` : "暂无调用记录"}
          icon="shield"
        >
          <ProgressBar
            value={successRate}
            tone={rateTone === "default" ? "blue" : rateTone}
          />
        </MetricCard>
        <MetricCard
          label="Token 消耗"
          value={formatNumber((totals?.prompt_tokens ?? 0) + (totals?.completion_tokens ?? 0))}
          note={`输入 ${formatNumber(totals?.prompt_tokens ?? 0)} · 输出 ${formatNumber(
            totals?.completion_tokens ?? 0
          )}`}
          icon="trend"
        />
        <MetricCard
          label="平均延迟"
          value={`${Math.round(average)} ms`}
          note="包含上游排队时间"
          icon="timer"
        />
      </div>

      {error ? <ErrorBanner message={error} /> : null}

      <section className="card logs-card">
        <div className="card-head">
          <div>
            <span className="card-kicker">Request stream</span>
            <h2>请求记录</h2>
            <p>保留最近 100 条请求，并随状态文件持久化。</p>
          </div>
          <Badge tone={auto ? "green" : "neutral"} dot>
            {auto ? "实时更新" : "已暂停"}
          </Badge>
        </div>

        <div className="list-toolbar logs-toolbar">
          <SearchInput
            value={query}
            onChange={setQuery}
            placeholder="搜索模型、账号或错误…"
            label="搜索调用日志"
          />
          <Segmented
            items={[
              { value: "all", label: "全部", count: counts.all },
              { value: "ok", label: "成功", count: counts.ok },
              { value: "failed", label: "失败", count: counts.failed },
            ]}
            value={filter}
            onChange={setFilter}
            label="按结果筛选日志"
          />
          <span className="toolbar-count">
            显示 {rows.length} / {counts.all}
          </span>
        </div>

        {counts.all === 0 ? (
          <EmptyState
            icon="logs"
            title="还没有调用记录"
            description="通过 /v1 接口发起一次请求，日志会出现在这里；也可以打开调试台直接测试。"
            action={
              <a className="btn btn-secondary btn-sm" href="#/playground">
                <Icon name="playground" size={15} />
                <span>打开调试台</span>
              </a>
            }
          />
        ) : rows.length === 0 ? (
          <EmptyState
            compact
            icon="search"
            title="没有匹配的请求"
            description="调整搜索词或结果筛选后再试。"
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
        ) : (
          <div className="table-wrap">
            <table className="logs-table">
              <thead>
                <tr>
                  <th>时间</th>
                  <th>模型</th>
                  <th>账号</th>
                  <th>方式</th>
                  <th>Token</th>
                  <th className="align-right">耗时</th>
                  <th>状态</th>
                  <th>错误</th>
                  <th className="align-right">详情</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((record, index) => (
                  <tr key={`${record.at}-${index}`}>
                    <td>
                      <div className="cell-strong">{formatRelative(record.at)}</div>
                      <div className="cell-sub mono">
                        {new Date(record.at).toLocaleTimeString("zh-CN")}
                      </div>
                    </td>
                    <td>
                      <code className="cell-code">{record.model}</code>
                    </td>
                    <td>
                      {record.account_name || <span className="muted-cell">—</span>}
                    </td>
                    <td>
                      {record.stream ? (
                        <Badge tone="blue">stream</Badge>
                      ) : (
                        <Badge tone="neutral">block</Badge>
                      )}
                    </td>
                    <td className="mono-cell">
                      {formatNumber(record.prompt_tokens)} / {formatNumber(record.completion_tokens)}
                    </td>
                    <td className="align-right mono-cell">{record.latency_ms} ms</td>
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
                    <td>
                      {record.error ? (
                        <span className="error-cell" title={humanizeError(record.error)}>
                          {humanizeError(record.error)}
                        </span>
                      ) : (
                        <span className="muted-cell">—</span>
                      )}
                    </td>
                    <td className="align-right">
                      <IconButton
                        icon="chevronRight"
                        label="查看请求详情"
                        onClick={() => setSelected(record)}
                      />
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      <Drawer
        open={Boolean(selected)}
        onClose={() => setSelected(null)}
        title="请求详情"
        description={selected ? formatDateTime(selected.at) : undefined}
        size="md"
      >
        {selected ? (
          <div className="request-detail">
            <div className={`request-result ${selected.ok ? "is-ok" : "is-failed"}`}>
              <span className="request-result-icon">
                <Icon name={selected.ok ? "circleCheck" : "circleAlert"} size={22} />
              </span>
              <div>
                <strong>{selected.ok ? "请求成功" : "请求失败"}</strong>
                <span>
                  状态码 {selected.status || "—"} · 耗时 {selected.latency_ms} ms
                </span>
              </div>
            </div>

            <dl className="detail-grid">
              <div>
                <dt>请求时间</dt>
                <dd>{formatDateTime(selected.at)}</dd>
              </div>
              <div>
                <dt>模型</dt>
                <dd className="mono">{selected.model}</dd>
              </div>
              <div>
                <dt>账号</dt>
                <dd>{selected.account_name || "—"}</dd>
              </div>
              <div>
                <dt>传输方式</dt>
                <dd>{selected.stream ? "流式（SSE）" : "非流式"}</dd>
              </div>
              <div>
                <dt>状态码</dt>
                <dd>{selected.status || "—"}</dd>
              </div>
              <div>
                <dt>响应耗时</dt>
                <dd>{selected.latency_ms} ms</dd>
              </div>
              <div>
                <dt>输入 Token</dt>
                <dd>{formatNumber(selected.prompt_tokens)}</dd>
              </div>
              <div>
                <dt>输出 Token</dt>
                <dd>{formatNumber(selected.completion_tokens)}</dd>
              </div>
              {selected.credit != null ? (
                <div>
                  <dt>消耗额度</dt>
                  <dd>{selected.credit}</dd>
                </div>
              ) : null}
              {selected.cache_hit_tokens || selected.cache_miss_tokens || selected.cache_write_tokens ? (
                <div>
                  <dt>缓存 Token（命中/未命中/写入）</dt>
                  <dd>
                    {formatNumber(selected.cache_hit_tokens ?? 0)} /{" "}
                    {formatNumber(selected.cache_miss_tokens ?? 0)} /{" "}
                    {formatNumber(selected.cache_write_tokens ?? 0)}
                  </dd>
                </div>
              ) : null}
            </dl>

            {selected.error ? (
              <section className="detail-section">
                <div className="detail-section-head">
                  <h3>错误信息</h3>
                </div>
                <pre className="error-detail">{humanizeError(selected.error)}</pre>
              </section>
            ) : null}
          </div>
        ) : null}
      </Drawer>
    </>
  );
}
