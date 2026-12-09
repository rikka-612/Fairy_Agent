import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export type UsageBucket = {
  calls: number;
  promptTokens: number;
  cachedTokens: number;
  completionTokens: number;
  totalTokens: number;
};

export type ModelUsage = {
  model: string;
  provider: string;
  calls: number;
  promptTokens: number;
  cachedTokens: number;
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

/** Official API list prices in USD per 1M tokens: [inputPer1M, cacheHitPer1M, outputPer1M]. */
function pricePerMillion(provider: string, model: string): [number, number, number] | null {
  const m = model.toLowerCase();
  const p = provider.toLowerCase();
  // DeepSeek (cache hit = 0.1x)
  if (m.includes("deepseek")) {
    if (m.includes("reasoner") || m.includes("r1") || m.includes("pro")) return [0.55, 0.14, 2.19];
    return [0.28, 0.028, 0.42];
  }
  // Google Gemini / Gemma (implicit cache hit ~0.1x–0.25x)
  if (p === "google" || m.includes("gemini") || m.includes("gemma")) {
    if (m.includes("gemma") || m.includes("lite")) return [0.1, 0.025, 0.4];
    if (m.includes("carbon")) return [2.5, 0.25, 15.0];
    if (m.includes("pro") || m.includes("neon")) return [1.25, 0.125, 10.0];
    if (m.includes("flash") || m.includes("hydrogen")) return [0.3, 0.03, 2.5];
    return [1.25, 0.125, 10.0];
  }
  // OpenAI (cached input ~0.1x–0.25x)
  if (p === "openai" || m.startsWith("gpt-") || m.startsWith("o1") || m.startsWith("o3") || m.startsWith("o4")) {
    if (m.includes("mini") || m.includes("nano") || m.includes("luna")) return [0.25, 0.025, 2.0];
    if (m.includes("gpt-4o")) return [2.5, 1.25, 10.0];
    return [2.0, 0.2, 10.0];
  }
  // Anthropic (cache read = 0.1x)
  if (m.includes("claude")) {
    if (m.includes("opus") || m.includes("fable")) return [15.0, 1.5, 75.0];
    if (m.includes("haiku")) return [0.8, 0.08, 4.0];
    return [3.0, 0.3, 15.0];
  }
  // Qwen / DashScope
  if (p === "dashscope" || m.includes("qwen")) {
    if (m.includes("max")) return [1.6, 0.32, 6.4];
    if (m.includes("flash") || m.includes("turbo")) return [0.05, 0.01, 0.2];
    return [0.4, 0.08, 1.2];
  }
  // Zhipu / GLM
  if (p === "zhipu" || m.includes("glm")) {
    if (m.includes("flash")) return [0.02, 0.005, 0.02];
    return [0.7, 0.14, 2.0];
  }
  // Kimi Code: a membership plan, not paid per token
  if (p.startsWith("kimi-code")) return null;
  // Moonshot / Kimi
  if (p === "moonshot" || m.includes("kimi") || m.includes("moonshot")) {
    return [0.6, 0.15, 2.5];
  }
  // xAI / Grok
  if (p === "xai" || m.includes("grok")) {
    if (m.includes("mini")) return [0.3, 0.075, 0.5];
    return [3.0, 0.75, 15.0];
  }
  return null;
}

const USD_TO_CNY = 7.25;

function estimateModelUsd(m: ModelUsage): number | null {
  const rate = pricePerMillion(m.provider, m.model);
  if (!rate) return null;
  const cached = Math.min(m.cachedTokens || 0, m.promptTokens);
  const uncachedIn = Math.max(0, m.promptTokens - cached);
  // Thinking tokens (total - prompt - completion) are billed at output rate.
  const billableOut = Math.max(m.completionTokens, m.totalTokens - m.promptTokens);
  return (uncachedIn * rate[0] + cached * rate[1] + billableOut * rate[2]) / 1_000_000;
}

function fmtCost(usd: number): string {
  const cny = usd * USD_TO_CNY;
  const usdStr = usd < 0.01 ? `$${usd.toFixed(4)}` : `$${usd.toFixed(2)}`;
  const cnyStr = cny < 0.01 ? `¥${cny.toFixed(4)}` : `¥${cny.toFixed(2)}`;
  return `≈ ${cnyStr} (${usdStr})`;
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
    today: { calls: 0, promptTokens: 0, cachedTokens: 0, completionTokens: 0, totalTokens: 0 },
    week: { calls: 0, promptTokens: 0, cachedTokens: 0, completionTokens: 0, totalTokens: 0 },
    all: { calls: 0, promptTokens: 0, cachedTokens: 0, completionTokens: 0, totalTokens: 0 },
    byModel: [],
    bySlot: [],
    daily: [],
  };

  const maxDaily = Math.max(1, ...summary.daily.map((d) => d.totalTokens));
  const maxModel = Math.max(1, ...summary.byModel.map((m) => m.totalTokens));
  const maxSlot = Math.max(1, ...summary.bySlot.map((s) => s.totalTokens));
  const allUsd = summary.byModel.reduce((acc, m) => acc + (estimateModelUsd(m) ?? 0), 0);
  const avgUsdPerToken = summary.all.totalTokens > 0 ? allUsd / summary.all.totalTokens : 0;

  return (
    <div className="usage-view">
      <div className="usage-cards">
        {[
          { label: "今日", bucket: summary.today, usd: summary.today.totalTokens * avgUsdPerToken },
          { label: "近 7 天", bucket: summary.week, usd: summary.week.totalTokens * avgUsdPerToken },
          { label: "累计", bucket: summary.all, usd: allUsd },
        ].map(({ label, bucket, usd }) => (
          <div className="usage-kpi" key={label}>
            <div className="usage-kpi-label">{label}</div>
            <div className="usage-kpi-val">{fmtTokens(bucket.totalTokens)}</div>
            {bucket.totalTokens > 0 && (
              <div className="usage-kpi-cost">{fmtCost(usd)}</div>
            )}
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
                      <span>
                        输入 {fmtTokens(m.promptTokens)}
                        {m.cachedTokens > 0 && m.promptTokens > 0
                          ? `（缓存 ${Math.round((m.cachedTokens / m.promptTokens) * 100)}%）`
                          : ""}
                        {" · "}输出 {fmtTokens(m.completionTokens)}
                      </span>
                      {(() => {
                        const cost = estimateModelUsd(m);
                        return cost !== null ? <span className="usage-row-cost">{fmtCost(cost)}</span> : null;
                      })()}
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
