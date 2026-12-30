import { useMemo } from "react";
import type { RequestRecord } from "../types";

const BUCKET_COUNT = 12;

function shortTime(ms: number) {
  const date = new Date(ms);
  const now = new Date();
  if (date.toDateString() === now.toDateString()) {
    return date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
  }
  return date.toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

export function ActivityChart({ records }: { records: RequestRecord[] }) {
  const data = useMemo(() => {
    if (records.length === 0) return null;
    const ordered = [...records].sort((a, b) => a.at - b.at);
    const first = ordered[0].at;
    const last = ordered[ordered.length - 1].at;
    const span = Math.max(last - first, 1);
    const size = Math.max(1, Math.ceil(span / BUCKET_COUNT));
    const buckets = Array.from({ length: BUCKET_COUNT }, (_, index) => ({
      start: first + index * size,
      end: Math.min(last, first + (index + 1) * size),
      ok: 0,
      failed: 0,
    }));
    ordered.forEach((record) => {
      const index = Math.min(BUCKET_COUNT - 1, Math.max(0, Math.floor((record.at - first) / size)));
      if (record.ok) buckets[index].ok += 1;
      else buckets[index].failed += 1;
    });
    const max = Math.max(1, ...buckets.map((bucket) => bucket.ok + bucket.failed));
    return { buckets, max, first, last };
  }, [records]);

  if (!data) {
    return (
      <div className="chart-empty">
        <span className="chart-empty-line" />
        <span>还没有调用数据</span>
      </div>
    );
  }

  const { buckets, max, first, last } = data;
  const labels = [buckets[0], buckets[Math.floor(BUCKET_COUNT / 2)], buckets[BUCKET_COUNT - 1]];

  return (
    <div className="activity-chart">
      <div
        className="chart-plot"
        role="img"
        aria-label={`最近 ${records.length} 条请求的分布式图，成功请求与失败请求按时间堆叠`}
      >
        <div className="chart-grid" aria-hidden="true">
          <span />
          <span />
          <span />
          <span />
        </div>
        <div className="chart-bars">
          {buckets.map((bucket, index) => {
            const total = bucket.ok + bucket.failed;
            const okHeight = total ? (bucket.ok / total) * 100 : 0;
            const failHeight = total ? (bucket.failed / total) * 100 : 0;
            const from = shortTime(bucket.start);
            const to = shortTime(bucket.end);
            const tip = `${from} – ${to}\n成功 ${bucket.ok} · 失败 ${bucket.failed}`;
            return (
              <div className="chart-column" key={index}>
                <div className="chart-bar-area">
                  {total > 0 ? (
                    <div
                      className="chart-bar"
                      style={{ height: `${Math.max(4, (total / max) * 100)}%` }}
                      title={tip}
                    >
                      <span className="chart-seg chart-seg-ok" style={{ height: `${okHeight}%` }} />
                      {bucket.failed > 0 ? (
                        <span className="chart-seg chart-seg-fail" style={{ height: `${failHeight}%` }} />
                      ) : null}
                    </div>
                  ) : (
                    <span className="chart-zero" aria-hidden="true" />
                  )}
                </div>
              </div>
            );
          })}
        </div>
      </div>
      <div className="chart-axis" aria-hidden="true">
        <span>{shortTime(first)}</span>
        <span>{shortTime(labels[1].start)}</span>
        <span>{shortTime(last)}</span>
      </div>
      <div className="chart-legend">
        <span>
          <i className="legend-dot legend-ok" />
          成功
        </span>
        <span>
          <i className="legend-dot legend-fail" />
          失败
        </span>
        <span className="chart-legend-note">最近 {records.length} 条请求</span>
      </div>
    </div>
  );
}
