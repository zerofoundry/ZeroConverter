import { useImperativeHandle, useState, type Ref } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowDown,
  ArrowUp,
  FileDown,
  FileText,
  Files,
  Images,
  ListOrdered,
  Plus,
  Scissors,
  X,
} from "lucide-react";
import { fileName, usePdfTools } from "../application/usePdfTools";
import type { PdfAction } from "../application/pdfTypes";
import { useThumbnail } from "../application/thumbnailService";
import { PreviewPanel } from "./inspector/PreviewPanel";

const icons = {
  images: Images,
  render: Files,
  merge: ListOrdered,
  extract: Scissors,
  text: FileText,
  compact: FileDown,
};
interface Props {
  initial: string[];
  active: boolean;
  query: string;
  dropRef: Ref<(paths: string[]) => void>;
  onSubmitted: (id: string) => void;
}
function PageImage({ path }: { path: string }) {
  const url = useThumbnail(path);
  return url ? <img className="h-9 w-9 rounded-control object-cover" alt="" src={url} /> : <Images size={20} />;
}
export function PdfWorkspace({ initial, active, query, dropRef, onSubmitted }: Props) {
  const { t } = useTranslation();
  const p = usePdfTools(initial, onSubmitted);
  const [focus, setFocus] = useState("");
  useImperativeHandle(dropRef, () => p.drop);
  if (!active) return null;
  const shown = p.inputs
    .map((path, index) => ({ path, index, name: fileName(path) }))
    .filter((item) => item.name.toLowerCase().includes(query.trim().toLowerCase()));
  const current = shown.find((item) => item.path === focus) ?? shown[0];
  const image = p.action === "images";
  const selected = current?.path;
  const title = t(`pdfTools.${p.action}`);
  return (
    <>
      <aside className="shell-left flex min-h-0 flex-col select-none">
        <div className="zc-rail-logo">
          <span className="zc-rail-brand">ZeroConverter</span>
        </div>
        <fieldset disabled={p.busy} className="min-h-0 min-w-0 flex-1 space-y-3 overflow-y-auto p-4 text-[12px]">
          <h2 className="zc-label">{t("pdfTools.title")}</h2>
          <div className="grid grid-cols-2 gap-2">
            {(Object.keys(icons) as PdfAction[]).map((action) => {
              const Icon = icons[action];
              return (
                <button
                  key={action}
                  className="zc-frame"
                  aria-pressed={action === p.action}
                  disabled={!p.caps?.actions.includes(action)}
                  onClick={() => {
                    p.choose(action);
                    setFocus("");
                  }}
                >
                  <Icon size={18} />
                  {t(`pdfTools.${action}`)}
                </button>
              );
            })}
          </div>
          {p.caps && !p.caps.actions.includes("render") && (
            <p className="text-text-secondary">{t("pdfTools.unavailable")}</p>
          )}
          {p.available && (
            <div className="space-y-3 border-t border-separator pt-4">
              <h3 className="zc-label">{t("rail.options")}</h3>
              {p.rendering && (
                <>
                  <label className="block">
                    {t("inspector.format")}
                    <select
                      className="zc-field mt-1"
                      value={p.format}
                      onChange={(e) => p.setFormat(e.target.value)}
                    >
                      {p.caps?.render_formats.map((f) => (
                        <option key={f} value={f}>
                          {f.toUpperCase()}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="block">
                    DPI
                    <input
                      type="number"
                      min={1}
                      max={600}
                      className="zc-field mt-1"
                      value={p.dpi}
                      onChange={(e) => p.setDpi(e.target.value)}
                    />
                  </label>
                </>
              )}
              {p.hasRange && (
                <label className="block">
                  {t("pdfTools.pages")}
                  <input
                    dir="ltr"
                    className="zc-field mt-1"
                    required={p.action === "extract"}
                    value={p.pages}
                    onChange={(e) => p.setPages(e.target.value)}
                    placeholder={p.action === "extract" ? "1, 3-5" : t("pdfTools.all")}
                  />
                </label>
              )}
              {p.many && (
                <button className="zc-btn zc-btn-secondary w-full" disabled={p.inputs.length < 2} onClick={p.sort}>
                  {t("pdfTools.sort")}
                </button>
              )}
              <p className="leading-relaxed text-text-secondary">{t(`pdfTools.${p.action}Hint`)}</p>
            </div>
          )}
        </fieldset>
        <div className="p-4">
          <button className="zc-btn zc-btn-lg zc-btn-primary w-full" onClick={p.submit} disabled={!p.canSubmit}>
            {t("rail.convert")}
          </button>
        </div>
      </aside>
      <main className="shell-main flex min-h-0 flex-col">
        <header className="flex shrink-0 flex-wrap items-center justify-between gap-2 px-5 py-3">
          <h2 className="type-panel-header">
            {title} <span className="text-text-tertiary">{p.inputs.length || ""}</span>
          </h2>
          <button className="zc-btn zc-btn-sm zc-btn-secondary" disabled={p.busy || !p.available} onClick={p.pick}>
            <Plus size={14} />
            {t("queue.addFiles")}
          </button>
        </header>
        {(p.error || p.wrongCount) && (
          <p role="alert" className="break-words px-5 py-2 text-[12px] text-danger">
            {p.error || t("pdfTools.one")}
          </p>
        )}
        <div className="min-h-0 flex-1 overflow-y-auto">
          {shown.map(({ path, index: i, name }) => (
            <div key={i} className="zc-file-row" data-active={selected === path}>
              <button
                className="flex min-w-0 flex-1 items-center gap-3 text-start text-[12px]"
                onClick={() => setFocus(path)}
                aria-pressed={selected === path}
              >
                <span className="text-text-tertiary">{i + 1}</span>
                {image ? <PageImage path={path} /> : <FileText size={18} />}
                <span className="truncate" title={path} dir="auto">
                  {name}
                </span>
              </button>
              {p.many && (
                <>
                  <button
                    className="zc-icon-btn"
                    aria-label={t("pdfTools.up", { name })}
                    disabled={p.busy || !!query.trim() || i === 0}
                    onClick={() => {
                      setFocus(path);
                      p.move(i, -1);
                    }}
                  >
                    <ArrowUp size={15} />
                  </button>
                  <button
                    className="zc-icon-btn"
                    aria-label={t("pdfTools.down", { name })}
                    disabled={p.busy || !!query.trim() || i === p.inputs.length - 1}
                    onClick={() => {
                      setFocus(path);
                      p.move(i, 1);
                    }}
                  >
                    <ArrowDown size={15} />
                  </button>
                </>
              )}
              <button
                className="zc-icon-btn"
                disabled={p.busy}
                aria-label={t("queue.remove", { name })}
                onClick={() => p.remove(i)}
              >
                <X size={14} />
              </button>
            </div>
          ))}
          {!shown.length && (
            <div className="grid h-full place-items-center text-[13px] text-text-secondary">
              {p.inputs.length ? (
                t("queue.noMatches", { query })
              ) : (
                <button className="zc-btn zc-btn-primary" disabled={!p.available || p.busy} onClick={p.pick}>
                  <Plus size={15} />
                  {t("queue.addFiles")}
                </button>
              )}
            </div>
          )}
        </div>
      </main>
      <PreviewPanel
        images={image ? shown : []}
        path={image ? selected : undefined}
        name={current?.name}
        kind={image ? "image" : "pdf"}
        model={{
          identity: selected ?? "pdf",
          empty: !selected ? { id: "message", title: t("inspector.none") } : undefined,
          source: current
            ? {
                id: "facts",
                title: t("inspector.source"),
                rows: [
                  { label: t("inspector.format"), value: current.name.split(".").pop()?.toUpperCase() ?? "—" },
                  ...(p.inspection?.page_count
                    ? [{ label: t("pdfTools.pages"), value: String(p.inspection.page_count) }]
                    : []),
                ],
              }
            : undefined,
          outcome: current
            ? {
                id: "facts",
                title: t("inspector.result"),
                rows: [
                  {
                    label: t("inspector.format"),
                    value: p.rendering ? p.format.toUpperCase() : p.action === "text" ? "TXT" : "PDF",
                  },
                  ...(image ? [{ label: t("pdfTools.pages"), value: String(p.inputs.length) }] : []),
                ],
              }
            : undefined,
          folder: {
            id: "folder",
            title: t("inspector.saveTo"),
            path: p.folder || t("pdfTools.beside"),
            full: p.folder || t("pdfTools.beside"),
            change: t("inspector.change"),
            reset: p.folder ? t("inspector.reset") : undefined,
            disabled: p.busy,
          },
        }}
        onIntent={(intent) => {
          if (intent === "chooseFolder") void p.destination();
          if (intent === "resetFolder") p.resetFolder();
        }}
      />
    </>
  );
}
