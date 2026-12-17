import { converterClient } from "./converterClient";
import { LARGE_INPUT_BYTES, formatSize } from "./converterStore";
import { quickTargets, loadPreferences } from "./quickTargets.mjs";
import i18n from "../i18n";
import { confirmAction, pickOutputDirectory } from "../platform/tauri/dialogGateway";
import { windowChrome } from "../platform/tauri/windowGateway";
import { receiptGateway } from "../platform/tauri/receiptGateway";
import { pdfGateway } from "../platform/tauri/pdfGateway";
import { onlyPdfs, fileName } from "./usePdfTools";
import type { PdfAction } from "./pdfTypes";
import type { QuickTarget } from "./quickTargets.mjs";

export const closeWheel = () => void windowChrome.close();

export function notifyQueue() {
  const channel = new BroadcastChannel("zc-wheel-submitted");
  channel.postMessage(null);
  channel.close();
}

export type WheelDocument = { inputs: string[]; action: PdfAction; format?: string };

export async function failWheel() {
  try {
    await receiptGateway.show({ tone: "warning", title: "ZeroConverter", body: i18n.t("native.wheel.unavailable") });
  } finally {
    closeWheel();
  }
}

export async function loadWheel() {
  const [paths, clipboard, [x,y]] = await converterClient.wheelSource();
  const prefs = loadPreferences();
  if (!clipboard && onlyPdfs(paths)) {
    const pdf = await pdfGateway.capabilities();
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
    if (!items.length) throw new Error("No PDF reader");
    return { items, prefs, anchor: { x, y }, title: paths.length === 1 ? fileName(paths[0]) :
      i18n.t("common.fileCount",{count:paths.length}), subtitle:"PDF", stacked: paths.length > 1,
      document: (id:string) => actions.get(id), run: async () => { throw new Error("Unknown document action"); } };
  }
  const [files, caps] = await Promise.all([converterClient.getFilesMetadata(paths), converterClient.getAppCapabilities()]);
  if (paths.length !== files.length || files.some((file,i) => file.path !== paths[i])) throw new Error("Selection changed");
  const combine = !clipboard && paths.length > 1 ? await pdfGateway.capabilities() : null;
  const descriptions = {
    combine: combine?.actions.includes("images") && paths.length <= combine.max_files ? i18n.t("pdfTools.images") : "",
    jpg: i18n.t("wheel.jpg"), webp: i18n.t("wheel.webp"), avif: i18n.t("wheel.avif"),
    pdf: i18n.t("wheel.pdf"), png: i18n.t("wheel.png"), dds: i18n.t("wheel.dds"),
    standard: i18n.t("wheel.standard"), high: i18n.t("wheel.high"),
    balanced: i18n.t("wheel.balanced"), small: i18n.t("wheel.small"),
  };
  const { items, actions } = quickTargets(caps, files, clipboard, i18n.t("wheel.more"), i18n.t("wheel.exact"),prefs,descriptions);
  if (!items.length) throw new Error("No common target");
  const large = files.filter(f => f.size_bytes > LARGE_INPUT_BYTES);
  return {
    items,
    prefs,
    anchor: { x, y },
    title: clipboard ? i18n.t("wheel.clipboard") : files.length === 1 ? files[0].name : i18n.t("common.fileCount",{count:files.length}),
    subtitle: [...new Set(files.map(file => file.extension.toUpperCase()))].join(" · "),
    stacked: files.length > 1,
    document: (id:string): WheelDocument | undefined => id === "pdf-one" ? {inputs:paths,action:"images"} : undefined,
    async run(id: string) {
      const action = actions.get(id);
      if (!action) throw new Error("Unknown target");
      if (large.length) {
        const size = formatSize(large.reduce((total, file) => total + file.size_bytes, 0));
        const what = large.length === 1 ? i18n.t("dialog.largeOne",{name:large[0].name,size})
          : i18n.t("dialog.largeMany",{count:large.length,size});
        if (!await confirmAction(i18n.t("dialog.largeWarning",{what}),i18n.t("dialog.largeTitle"),i18n.t("rail.convert"),i18n.t("common.cancel"))) return;
      }
      const folder = clipboard ? await pickOutputDirectory(i18n.t("dialog.selectOutput")) : null;
      if (clipboard && !folder) return;
      await converterClient.wheelSubmit(files.map(file => ({
        ...action.options,
        input_path: file.path, output_format: action.target, output_folder: folder,
        confirm_large: file.size_bytes > LARGE_INPUT_BYTES, overwrite: false, recycle_original: false,
      })));
      notifyQueue();
    },
  };
}
