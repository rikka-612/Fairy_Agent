import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { TRACKER_NOTICE, type MainView } from "./ChatTimeline";

export function useComposerSuggestion(input: string, {
  settled, view, conversationId, turnCount, mainMessages,
}: {
  settled: boolean;
  view: "main" | "short" | undefined;
  conversationId: string | null | undefined;
  turnCount: number | undefined;
  mainMessages?: MainView["messages"];
}) {
  const mainMessage = useMemo(() => mainMessages?.filter((message) => message.taint !== TRACKER_NOTICE).slice(-1)[0]?.id, [mainMessages]);
  const key = settled ? JSON.stringify([view, conversationId, turnCount, mainMessage]) : "";
  const [suggestion, setSuggestion] = useState<{ key: string; text: string } | null>(null);

  useEffect(() => {
    setSuggestion(null);
    if (!key) return;
    let current = true;
    const timer = window.setTimeout(async () => {
      const text = await invoke<string>("suggest_next").catch(() => "");
      if (current) setSuggestion({ key, text });
    }, 250);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [key]);

  if (suggestion?.key !== key || ((view === "main") && input.startsWith("/"))) return "";
  return suggestion.text !== input && suggestion.text.startsWith(input) ? suggestion.text : "";
}

export function ComposerGhost({ input, suggestion }: { input: string; suggestion: string }) {
  return (
    <div className="ghost" aria-hidden>
      <span className="ghost-typed">{input}</span>
      {suggestion.slice(input.length)}
    </div>
  );
}
