import { useCallback, useEffect, useState } from "react";
import { wheelGateway, type WheelShortcuts, type WheelStatus } from "../platform/tauri/wheelGateway";

export type { WheelShortcuts };
export type ShortcutSlot = "files" | "clipboard" | "drag";

/** The wheel's switch and its two global shortcuts, shared with the tray menu. */
export function useWheelShortcuts() {
  const [status, setStatus] = useState<WheelStatus | null>(null);
  const [recording, setRecording] = useState<ShortcutSlot | null>(null);
  const [error, setError] = useState("");

  const refresh = useCallback(() => {
    wheelGateway.status().then(setStatus, () => setStatus(null));
  }, []);
  useEffect(() => {
    refresh();
    // The tray can flip it while the window is in the background.
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, [refresh]);

  // The current keys would open the wheel instead of being recorded.
  useEffect(() => {
    if (!recording) return;
    void wheelGateway.suspend(true).catch(() => {});
    const stop = () => setRecording(null);
    window.addEventListener("blur", stop);
    return () => {
      window.removeEventListener("blur", stop);
      void wheelGateway.suspend(false).catch(() => {});
    };
  }, [recording]);

  const save = useCallback(
    (patch: Partial<WheelShortcuts>) => {
      if (!status) return;
      const { enabled, files, clipboard, mouse, drag } = { ...status, ...patch };
      wheelGateway.configure({ enabled, files, clipboard, mouse, drag }).then(
        (next) => {
          setStatus(next);
          setError("");
        },
        (e) => {
          setError(String(e));
          refresh();
        },
      );
    },
    [status, refresh],
  );

  return { status, recording, setRecording, save, error };
}
