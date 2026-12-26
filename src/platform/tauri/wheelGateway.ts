import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { transportInvoke } from "./ipc";

export interface WheelShortcuts {
  enabled: boolean;
  /** Shown and stored as written, for example "Alt+Q". Empty turns it off. */
  files: string;
  clipboard: string;
  /** "middle", "x1", "x2" or "". */
  mouse: string;
  /** "Space", a letter, a digit, "F1"…"F12" or "". */
  drag: string;
}

export type WheelShape = { round: boolean; left: number; top: number; right: number; bottom: number };

/** "release": the wheel button let go. "end": a drag ended. "over"/"drop": files dragged onto the wheel. */
export type WheelPointer = { kind: "release" | "end" | "over" | "drop"; x: number; y: number };
export interface WheelStatus extends WheelShortcuts {
  /** False while another program holds the same keys. */
  files_ok: boolean;
  clipboard_ok: boolean;
}

export const wheelGateway = {
  status: () => transportInvoke<WheelStatus>("wheel_status"),
  configure: (shortcuts: WheelShortcuts) => transportInvoke<WheelStatus>("wheel_configure", { shortcuts }),
  /** Releases both keys while new ones are being recorded. */
  suspend: (suspended: boolean) => transportInvoke<void>("wheel_suspend", { suspended }),
  /** Only these parts of the window show and take clicks, in window pixels. `null`: all of it. Empty: none. */
  region: (shapes: WheelShape[] | null, opened: number) => transportInvoke<void>("wheel_region", { shapes, opened }),
  /** Settings › Video, where FFmpeg is installed. */
  openVideoSettings: () => transportInvoke<void>("wheel_open_settings", { section: "video" }),
  /** Notes why a wheel gave up, in the diagnostics log. */
  log: (message: string) => transportInvoke<void>("wheel_log", { message }),
  /** A key press handed this waiting window a selection. */
  onOpen: (handler: (opened: number) => void) => listen<number>("wheel://open", (e) => handler(e.payload)),
  /** Pointer events from outside the page: the wheel button, and files dragged over it. */
  async onPointer(handler: (event: WheelPointer) => void) {
    const fromNative = await listen<WheelPointer>("wheel://pointer", (e) => handler(e.payload));
    const fromDrag = await getCurrentWebview().onDragDropEvent((e) => {
      const p = e.payload;
      if (p.type !== "over" && p.type !== "drop") return;
      const scale = window.devicePixelRatio || 1;
      handler({ kind: p.type, x: p.position.x / scale, y: p.position.y / scale });
    });
    return () => {
      fromNative();
      fromDrag();
    };
  },
};
