import { converterClient } from "./converterClient";
import { LARGE_INPUT_BYTES, formatSize } from "./converterStore";
import { quickTargets, loadPreferences } from "./quickTargets.mjs";
import i18n from "../i18n";
import { confirmAction, pickOutputDirectory } from "../platform/tauri/dialogGateway";
import { windowChrome } from "../platform/tauri/windowGateway";
import { receiptGateway } from "../platform/tauri/receiptGateway";
import { pdfGateway } from "../platform/tauri/pdfGateway";
import { wheelGateway, type WheelPointer } from "../platform/tauri/wheelGateway";
import { converterGateway } from "../platform/tauri/converterGateway";
export type { WheelPointer };
import { onlyPdfs, fileName } from "./usePdfTools";
import type { PdfAction } from "./pdfTypes";
import type { QuickTarget } from "./quickTargets.mjs";

let clear = () => {};

/** Empties the page, then hides the window. The next opening starts blank. */
export function closeWheel() {
  clear();
  // A wheel opened again before the timers run is not this one to hide.
  const closing = current;
  let done = false;
  const hide = () => {
    if (!done && closing === current) {
      done = true;
      // The next opening shows nothing until its wheel is drawn.
      lastRegion = "[]";
      revealing++;
      void wheelGateway.region([], current).catch(() => {});
      void windowChrome.close();
    }
  };
  // Two frames let the empty page reach the screen. The timer covers a page
  // that no longer paints: a window left open would catch clicks unseen.
  requestAnimationFrame(() => requestAnimationFrame(hide));
  setTimeout(hide, 80);
}

export function notifyQueue() {
  const channel = new BroadcastChannel("zc-wheel-submitted");
  channel.postMessage(null);
  channel.close();
}

export type WheelDocument = { inputs: string[]; action: PdfAction; format?: string };

/** The files under a mouse press or drag cannot be converted: not our business. */
export class NothingToConvert extends Error {
  constructor(public quiet: boolean, detail = "") {
    super("Nothing to convert" + (detail ? ": " + detail : ""));
  }
}

const describe = (files: { extension: string; kind: string; probe_status?: string }[]) =>
  [...new Set(files.map(f => f.extension.toLowerCase() + "/" + f.kind + (f.probe_status === "Failed" ? "/failed" : "")))].join(", ");

/** Closes a wheel that could not load. A notice, unless the press was not aimed at the wheel. */
export function giveUp(error: unknown) {
  void wheelGateway.log(String(error)).catch(() => {});
  if (error instanceof NothingToConvert && error.quiet) closeWheel();
  else void failWheel();
}

export async function failWheel() {
  const failed = current;
  try {
    await receiptGateway.show({ tone: "warning", title: "ZeroConverter", body: i18n.t("native.wheel.unavailable") });
  } finally {
    if (failed === current) closeWheel();
  }
}

/** Runs a choice, then closes its wheel. A newer wheel opened over a prompt of this one stays. */
export async function runChoice(choice: () => Promise<void>) {
  const mine = current;
  try {
    await choice();
    if (mine === current) closeWheel();
  } catch {
    if (mine === current) await failWheel();
    else await receiptGateway.show({ tone: "warning", title: "ZeroConverter", body: i18n.t("native.wheel.unavailable") });
  }
}

// A waiting wheel asks for these while hidden, so a key press does not.
let appCaps: ReturnType<typeof converterClient.getAppCapabilities> | undefined;
let pdfCaps: ReturnType<typeof pdfGateway.capabilities> | undefined;
const cached = <T,>(get: () => Promise<T>, keep: (p: Promise<T> | undefined) => void) => {
  const p = get();
  p.catch(() => keep(undefined));
  keep(p);
  return p;
};
const appCapabilities = () => appCaps ?? cached(converterClient.getAppCapabilities, p => { appCaps = p; });
const pdfCapabilities = () => pdfCaps ?? cached(pdfGateway.capabilities, p => { pdfCaps = p; });

/** Calls `open` with the number of each opening, including one already under way. */
export function watchOpenings(show: (opened: number) => void, reset: () => void): () => void {
  clear = reset;
  const open = (opened: number) => {
    if (opened !== current) {
      // The app blanked the window for this opening, and any shape still on
      // its way belongs to the one before. Without this the new wheel, drawn
      // in the same place in the window, would never be revealed.
      current = opened;
      lastRegion = "[]";
      revealing++;
    }
    show(opened);
  };
  void appCapabilities();
  void pdfCapabilities();
  let live = true;
  let stop: (() => void) | undefined;
  // Listen first, then ask, so an opening between the two is never missed.
  void wheelGateway.onOpen(open).then(unlisten => {
    if (!live) return unlisten();
    stop = unlisten;
    converterClient.wheelSource().then(source => open(source.opened), () => {});
  });
  return () => {
    live = false;
    stop?.();
  };
}

/** Gives up on a wheel that cannot load, instead of showing "Checking" forever. */
export function withinTime<T>(work: Promise<T>, ms = 4000): Promise<T> {
  return Promise.race([work, new Promise<T>((_, fail) => setTimeout(() => fail(new Error("Wheel timed out")), ms))]);
}

/** Pointer events for the open wheel. Returns a function that stops them. */
export function watchPointer(handler: (event: WheelPointer) => void): () => void {
  let live = true;
  let stop: (() => void) | undefined;
  void wheelGateway.onPointer(handler).then(unlisten => {
    if (live) stop = unlisten;
    else unlisten();
  });
  return () => {
    live = false;
    stop?.();
  };
}

let lastRegion = "";
/** Reports the drawn parts of the wheel, in CSS pixels, so clicks beside it reach Explorer. */
export function setWheelRegion(parts: { round: boolean; rect: DOMRect }[]) {
  const scale = window.devicePixelRatio || 1;
  const shapes = parts.map(({ round, rect }) => ({
    round,
    left: Math.floor(rect.left * scale),
    top: Math.floor(rect.top * scale),
    right: Math.ceil(rect.right * scale),
    bottom: Math.ceil(rect.bottom * scale),
  }));
  const key = JSON.stringify(shapes);
  if (key === lastRegion) return;
  lastRegion = key;
  // Reveal the new parts only once they are on screen. Sooner, the window
  // would show its previous frame through the new shape for a moment.
  const mine = ++revealing;
  const send = () => {
    if (mine === revealing) void wheelGateway.region(shapes, current).catch(() => { lastRegion = ""; });
  };
  requestAnimationFrame(() => requestAnimationFrame(send));
  // A window that does not paint (hidden, throttled) still gets its region.
  setTimeout(send, 60);
}
let revealing = 0;
/** The opening this page is drawing. */
let current = 0;

/**
 * A dialog shows only itself, with its round corners. The whole window would
 * lose its see-through background: black around the dialog, and at times the
 * window's own title.
 */
export function watchDialogRegion(dialog: Element): () => void {
  const update = () => {
    // Layout box, without the opening animation's small move and scale.
    const b = dialog instanceof HTMLElement
      ? new DOMRect(dialog.offsetLeft, dialog.offsetTop, dialog.offsetWidth, dialog.offsetHeight)
      : dialog.getBoundingClientRect();
    if (!b.width || !b.height) return;
    const r = Math.min(parseFloat(getComputedStyle(dialog).borderTopLeftRadius) || 0, b.width / 2, b.height / 2);
    const d = r * 2;
    setWheelRegion([
      { round: false, rect: new DOMRect(b.left + r, b.top, b.width - d, b.height) },
      { round: false, rect: new DOMRect(b.left, b.top + r, b.width, b.height - d) },
      ...(r > 0 ? [
        { round: true, rect: new DOMRect(b.left, b.top, d, d) },
        { round: true, rect: new DOMRect(b.right - d, b.top, d, d) },
        { round: true, rect: new DOMRect(b.left, b.bottom - d, d, d) },
        { round: true, rect: new DOMRect(b.right - d, b.bottom - d, d, d) },
      ] : []),
    ]);
  };
  const observer = new ResizeObserver(update);
  observer.observe(dialog);
  update();
  return () => observer.disconnect();
}

/** A wheel opened during a drag never had focus. A dialog after the drop needs it. */
export const focusWheel = () => void windowChrome.focus().catch(() => {});

export async function loadWheel() {
  const { paths: captured, hit, clipboard, anchor: [x, y], drag, quiet, opened, folder: shown } = await converterClient.wheelSource();
  // A PDF under the pointer in a mixed selection is what was meant, as below.
  let paths = hit && !onlyPdfs(captured) && onlyPdfs([hit]) ? [hit] : captured;
  const prefs = loadPreferences();
  if (!clipboard && onlyPdfs(paths)) {
    const pdf = await pdfCapabilities();
    const items: QuickTarget[] = [];
    const actions = new Map<string, WheelDocument>();
    const add = (action: PdfAction, label: string, format?: string) => {
      if (!pdf.actions.includes(action)) return;
      const id = format ?? action;
      items.push({ id, label, hint: i18n.t(`pdfTools.${action}`) });
      actions.set(id, {inputs: paths, action, format});
    };
    if (paths.length === 1) {
      for (const fmt of pdf.render_formats) add("render", fmt.toUpperCase(), fmt);
      add("text", "TXT");
      add("extract", "PDF");
      add("compact", "PDF ↓");
    } else if (paths.length <= pdf.max_files) {
      add("merge", "1 PDF");
    }
    if (!items.length) throw new NothingToConvert(quiet, "pdf");
    return { items, prefs, anchor: { x, y }, drag, title: paths.length === 1 ? fileName(paths[0]) :
      i18n.t("common.fileCount",{count:paths.length}), subtitle:"PDF", stacked: paths.length > 1,
      document: (id:string) => actions.get(id), run: async () => { throw new Error("Unknown document action"); } };
  }
  let [files, caps] = await Promise.all([converterClient.getFilesMetadata(paths), appCapabilities()]);
  if (paths.length !== files.length || files.some((file,i) => file.path !== paths[i])) throw new Error("Selection changed");
  // A selection that mixes pictures, sound and video has no common target:
  // the file under the pointer is what was meant.
  const kinds = new Set(files.map(f => f.kind));
  const pointed = hit ? files.find(f => f.path === hit) : undefined;
  if (kinds.size > 1 && pointed) {
    files = [pointed];
    paths = [pointed.path];
  }
  const combine = !clipboard && paths.length > 1 ? await pdfCapabilities() : null;
  const descriptions = {
    combine: combine?.actions.includes("images") && paths.length <= combine.max_files ? i18n.t("pdfTools.images") : "",
    jpg: i18n.t("wheel.jpg"), webp: i18n.t("wheel.webp"), avif: i18n.t("wheel.avif"),
    pdf: i18n.t("wheel.pdf"), png: i18n.t("wheel.png"), dds: i18n.t("wheel.dds"),
    standard: i18n.t("wheel.standard"), high: i18n.t("wheel.high"),
    balanced: i18n.t("wheel.balanced"), small: i18n.t("wheel.small"),
  };
  const { items, actions } = quickTargets(caps, files, clipboard, i18n.t("wheel.more"), i18n.t("wheel.exact"),prefs,descriptions);
  if (!items.length) throw new NothingToConvert(quiet, describe(files));
  const large = files.filter(f => f.size_bytes > LARGE_INPUT_BYTES);
  return {
    items,
    prefs,
    anchor: { x, y }, drag,
    title: clipboard ? i18n.t("wheel.clipboard") : files.length === 1 ? files[0].name : i18n.t("common.fileCount",{count:files.length}),
    subtitle: [...new Set(files.map(file => file.extension.toUpperCase()))].join(" · "),
    stacked: files.length > 1,
    document: (id:string): WheelDocument | undefined => id === "pdf-one" ? {inputs:paths,action:"images"} : undefined,
    async run(id: string) {
      const action = actions.get(id);
      if (!action) throw new Error("Unknown target");
      // Video goes through FFmpeg. Without it, Settings › Video offers the download.
      if (action.ffmpeg && !(await converterGateway.ffmpegStatus().then(s => s.available, () => false))) {
        await wheelGateway.openVideoSettings();
        return;
      }
      if (large.length) {
        const size = formatSize(large.reduce((total, file) => total + file.size_bytes, 0));
        const what = large.length === 1 ? i18n.t("dialog.largeOne",{name:large[0].name,size})
          : i18n.t("dialog.largeMany",{count:large.length,size});
        if (!await confirmAction(i18n.t("dialog.largeWarning",{what}),i18n.t("dialog.largeTitle"),i18n.t("rail.convert"),i18n.t("common.cancel"))) return;
      }
      // A clipboard picture goes to the folder Alt+V was pressed in; only a
      // view with no folder on disk asks where.
      const folder = clipboard ? shown || await pickOutputDirectory(i18n.t("dialog.selectOutput")) : null;
      if (clipboard && !folder) return;
      await converterClient.wheelSubmit(files.map(file => ({
        ...action.options,
        input_path: file.path, output_format: action.target, output_folder: folder,
        confirm_large: file.size_bytes > LARGE_INPUT_BYTES, overwrite: false, recycle_original: false,
      })), opened);
      notifyQueue();
    },
  };
}
