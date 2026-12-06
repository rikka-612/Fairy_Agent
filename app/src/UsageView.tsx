import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export type UsageBucket = {
  calls: number;
  promptTokens: number;
  completionTokens: number;
  totalTokens: number;
};

export type ModelUsage = {
  model: string;
  provider: string;
  calls: number;
  promptTokens: number;
  completionTokens: number;
  totalTokens: number;
};

export type SlotUsage = {
  slot: string;
  calls: number;
  totalTokens: number;
};

export type DailyUsage = {
  day: string;
  calls: number;
  totalTokens: number;
};

export type UsageSummary = {
  today: UsageBucket;
  week: UsageBucket;
  all: UsageBucket;
  byModel: ModelUsage[];
  bySlot: SlotUsage[];
  daily: DailyUsage[];
};

const SLOT_LABELS: Record<string, string> = {
  deep: "主对话",
  agent: "后台助手",
  fast: "轻量后台",
};

function fmtTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 10_000) return `${(n / 1_000).toFixed(1)}K`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(2)}K`;
  return String(n);
}

export function UsageView() {
  const [data, setData] = useState<UsageSummary | null>(null);
  const [loading, setLoading] = useState(true);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await invoke<UsageSummary>("usage_summary");
      setData(res);
    } catch {
      setData(null);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (loading && !data) {
    return (
      <div className="usage-view">
        <div className="usage-empty">正在读取用量…</div>
      </div>
    );
  }

  const summary = data ?? {
    today: { calls: 0, promptTokens: 0, completionTokens: 0, totalTokens: 0 },
    week: { calls: 0, promptTokens: 0, completionTokens: 0, totalTokens: 0 },
    all: { calls: 0, promptTokens: 0, completionTokens: 0, totalTokens: 0 },
    byModel: [],
    bySlot: [],
    daily: [],
  };

  const maxDaily = Math.max(1, ...summary.daily.map((d) => d.totalTokens));
  const maxModel = Math.max(1, ...summary.byModel.map((m) => m.totalTokens));
  const maxSlot = Math.max(1, ...summary.bySlot.map((s) => s.totalTokens));

  return (
    <div className="usage-view">
      <div className="usage-cards">
        {[
          { label: "今日", bucket: summary.today },
          { label: "近 7 天", bucket: summary.week },
          { label: "累计", bucket: summary.all },
        ].map(({ label, bucket }) => (
          <div className="usage-kpi" key={label}>
            <div className="usage-kpi-label">{label}</div>
            <div className="usage-kpi-val">{fmtTokens(bucket.totalTokens)}</div>
            <div className="usage-kpi-sub">
              {bucket.calls} 次 · 入 {fmtTokens(bucket.promptTokens)} / 出 {fmtTokens(bucket.completionTokens)}
            </div>
          </div>
        ))}
      </div>

      {summary.daily.length > 0 && (
        <section className="usage-section">
          <div className="usage-section-head">
            <span>近 7 天趋势</span>
            <button type="button" className="usage-refresh" onClick={() => void load()} disabled={loading}>
              {loading ? "刷新中…" : "刷新"}
            </button>
          </div>
          <div className="usage-bars">
            {summary.daily.map((d) => {
              const pct = d.totalTokens > 0 ? Math.max(8, Math.round((d.totalTokens / maxDaily) * 100)) : 0;
              return (
                <div
                  className="usage-bar-col"
                  key={d.day}
                  title={`${d.day}：${fmtTokens(d.totalTokens)} tokens（${d.calls} 次）`}
                >
                  <div className="usage-bar-track">
                    <div className="usage-bar-fill" style={{ height: `${pct}%` }} />
                  </div>
                  <span className="usage-bar-day">{d.day.slice(3)}</span>
                </div>
              );
            })}
          </div>
        </section>
      )}

      {summary.all.calls === 0 ? (
        <div className="usage-empty">
          还没有记录到模型用量，发几条消息后这里会自动统计。
        </div>
      ) : (
        <>
          {summary.byModel.length > 0 && (
            <section className="usage-section">
              <div className="usage-section-head">
                <span>按模型分布</span>
              </div>
              <ul className="usage-list">
                {summary.byModel.map((m) => (
                  <li className="usage-row" key={`${m.provider}:${m.model}`}>
                    <div className="usage-row-top">
                      <span className="usage-row-name">
                        <strong>{m.model}</strong>
                        <span className="usage-tag">{m.provider}</span>
                      </span>
                      <span className="usage-row-num">
                        {fmtTokens(m.totalTokens)} · {m.calls} 次
                      </span>
                    </div>
                    <div className="usage-meter">
                      <div
                        className="usage-meter-fill"
                        style={{ width: `${Math.max(4, Math.round((m.totalTokens / maxModel) * 100))}%` }}
                      />
                    </div>
                    <div className="usage-row-sub">
                      输入 {fmtTokens(m.promptTokens)} · 输出 {fmtTokens(m.completionTokens)}
                    </div>
                  </li>
                ))}
              </ul>
            </section>
          )}

          {summary.bySlot.length > 0 && (
            <section className="usage-section">
              <div className="usage-section-head">
                <span>按用途分布</span>
              </div>
              <ul className="usage-list">
                {summary.bySlot.map((s) => (
                  <li className="usage-row" key={s.slot}>
                    <div className="usage-row-top">
                      <span className="usage-row-name">
                        <strong>{SLOT_LABELS[s.slot] ?? s.slot}</strong>
                        <span className="usage-tag">{s.slot}</span>
                      </span>
                      <span className="usage-row-num">
                        {fmtTokens(s.totalTokens)} · {s.calls} 次
                      </span>
                    </div>
                    <div className="usage-meter">
                      <div
                        className="usage-meter-fill subtle"
                        style={{ width: `${Math.max(4, Math.round((s.totalTokens / maxSlot) * 100))}%` }}
                      />
                    </div>
                  </li>
                ))}
              </ul>
            </section>
          )}
        </>
      )}
    </div>
  );
}
