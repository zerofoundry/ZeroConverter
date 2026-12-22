import { useEffect, useState } from "react";
import { windowChrome } from "../platform/tauri/windowGateway";

export { openCommunity, communityUrl, openTrailer, trailerUrl } from "../platform/tauri/osGateway";
export const NEWS_VERSION = "0.3.0";
const key = "zeroconverter-news-" + NEWS_VERSION;

export function useWhatsNew(version: string | undefined, { ready, busy }: { ready: boolean; busy: boolean }) {
  const [state, setState] = useState<"waiting" | "open" | "done">("waiting");
  useEffect(() => {
    if (busy) {
      setState("done");
      return;
    }
    if (!ready || version !== NEWS_VERSION || state !== "waiting") return;

    // The hidden main webview can already exist while Explorer or the tray is in use.
    let cancelled = false;
    let timer: number;
    const check = () => {
      clearTimeout(timer);
      timer = window.setTimeout(async () => {
        try {
          if (!document.hasFocus() || !(await windowChrome.isVisible())) return;
          if (cancelled || !document.hasFocus() || document.hidden || document.querySelector("dialog[open]")) return;
          if (localStorage.getItem(key)) return;
          localStorage.setItem(key, "1");
          setState("open");
        } catch {
          // If visibility or persistence is unavailable, leave the entry in About.
        }
      }, 300);
    };
    check();
    window.addEventListener("focus", check);
    document.addEventListener("visibilitychange", check);
    return () => {
      cancelled = true;
      clearTimeout(timer);
      window.removeEventListener("focus", check);
      document.removeEventListener("visibilitychange", check);
    };
  }, [ready, busy, version, state]);

  return !busy && state === "open" ? () => setState("done") : null;
}
