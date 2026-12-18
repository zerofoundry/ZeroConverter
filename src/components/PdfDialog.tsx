import { useEffect, useImperativeHandle, useRef, type Ref } from "react";
import { useTranslation } from "react-i18next";
import { ArrowDown, ArrowUp, FileDown, FileText, Files, Folder, Images, ListOrdered, Plus, Scissors, X } from "lucide-react";
import { fileName, pagesFit, usePdfTools } from "../application/usePdfTools";
import type { PdfAction } from "../application/pdfTypes";

const icons = { images: Images, render: Files, merge: ListOrdered, extract: Scissors, text: FileText, compact: FileDown };
const inputClass = "h-8 rounded-control border border-border-subtle bg-surface-2 px-2 text-text-primary";

interface Props {
  initial: string[];
  dropRef?: Ref<(paths: string[]) => void>;
  locked?: PdfAction;
  format?: string;
  onClose: () => void;
  onSubmitted: (id: string) => void;
}

export function PdfDialog({ initial, locked, format, dropRef, onClose, onSubmitted }: Props) {
  const { t } = useTranslation();
  const ref = useRef<HTMLDialogElement>(null);
  const p = usePdfTools(initial, onSubmitted, locked, format);
  useImperativeHandle(dropRef, () => p.drop);
  useEffect(() => { ref.current?.showModal(); }, []);
  return (
    <dialog ref={ref} onCancel={e => { e.preventDefault(); if (!p.busy) onClose(); }}
      className="zc-dialog m-auto w-[min(620px,94vw)] max-h-[92vh] overflow-auto rounded-panel border border-border-subtle bg-surface-1 p-0 text-[13px] text-text-primary"
      aria-labelledby="pdf-title">
      <fieldset disabled={p.busy} className="flex min-w-0 flex-col gap-4 p-5">
        <header className="flex items-center justify-between">
          <h2 id="pdf-title" className="text-[16px] font-semibold">{locked ? t(`pdfTools.${locked}`) : t("pdfTools.title")}</h2>
          <button className="zc-icon-btn" onClick={onClose} aria-label={t("window.close")}><X size={16}/></button>
        </header>
        {!locked && <div className="grid grid-cols-3 gap-1.5">
          {(Object.keys(icons) as PdfAction[]).map(action => {
            const Icon = icons[action];
            return (
              <button key={action} onClick={() => p.choose(action)} aria-pressed={p.action === action}
                disabled={!p.caps?.actions.includes(action)}
                className="flex items-center gap-2 rounded-control border border-border-subtle px-3 py-2 text-start text-[12px] text-text-secondary hover:bg-surface-2 aria-pressed:border-accent aria-pressed:bg-surface-2 aria-pressed:text-text-primary disabled:opacity-40">
                <Icon size={16} className="shrink-0"/>{t(`pdfTools.${action}`)}
              </button>
            );
          })}
        </div>}
        {p.caps && !p.caps.actions.includes("render") &&
          <p className="text-text-secondary">{t("pdfTools.unavailable")}</p>}
        {p.available && <>
          <div className="flex items-center gap-2">
            {!locked && <button className="zc-btn zc-btn-secondary zc-btn-sm" onClick={p.pick}><Plus size={14}/>{t("queue.addFiles")}</button>}
            {p.many && p.inputs.length > 1 &&
              <button className="zc-btn zc-btn-ghost zc-btn-sm" onClick={p.sort}>{t("pdfTools.sort")}</button>}
            <span className="ms-auto text-[12px] text-text-secondary">
              {p.inspection?.page_count ? t("pdfTools.count", { total: p.inspection.page_count }) : t("common.fileCount", { count: p.inputs.length })}
            </span>
          </div>
          {p.inputs.length > 0 &&
            <ol className="max-h-[min(26vh,210px)] overflow-y-auto rounded-control border border-border-subtle bg-rail py-1">
              {p.inputs.map((path, i) => {
                const name = fileName(path);
                return (
                  <li key={i} className="flex items-center gap-1 px-2 hover:bg-surface-2">
                    <span className="w-7 text-center font-mono text-[11px] text-text-tertiary">{i+1}</span>
                    <bdi dir="auto" className="flex-1 truncate" title={path}>{name}</bdi>
                    {p.many && <>
                      <button className="zc-icon-btn" disabled={!i} onClick={() => p.move(i,-1)} aria-label={t("pdfTools.up",{name})}><ArrowUp size={14}/></button>
                      <button className="zc-icon-btn" disabled={i === p.inputs.length-1} onClick={() => p.move(i,1)} aria-label={t("pdfTools.down",{name})}><ArrowDown size={14}/></button>
                    </>}
                    {!locked && <button className="zc-icon-btn" onClick={() => p.remove(i)} aria-label={t("queue.remove",{name})}><X size={14}/></button>}
                  </li>
                );
              })}
            </ol>}
          {p.wrongCount && <p role="alert">{t("pdfTools.one")}</p>}
          {p.hasRange &&
            <div className="flex items-end gap-3">
              <label className="flex min-w-0 flex-1 flex-col gap-1">{t("pdfTools.pages")}
                <input dir="ltr" className={inputClass} value={p.pages} required={p.action === "extract"}
                  onChange={e => p.setPages(e.target.value)} placeholder={p.action === "extract" ? "1, 3-5" : t("pdfTools.all")}/>
              </label>
              {p.rendering && <>
                <select className={inputClass} aria-label={t("inspector.format")} value={p.format} onChange={e => p.setFormat(e.target.value)}>
                  {p.caps?.render_formats.map(f => <option key={f} value={f}>{f.toUpperCase()}</option>)}
                </select>
                <label className="flex flex-col gap-1">DPI
                  <input className={inputClass + " w-20"} type="number" min="1" max="600" value={p.dpi} onChange={e => p.setDpi(e.target.value)}/>
                </label>
              </>}
            </div>}
          <div className="flex items-center gap-2">
            <button className="flex min-w-0 items-center gap-2 text-text-secondary hover:text-text-primary" title={p.folder || t("dialog.selectOutput")} onClick={p.destination}>
              <Folder className="shrink-0" size={16}/><span className="truncate">{p.folder || t(p.many ? "pdfTools.beside" : "inspector.nextToSource")}</span>
            </button>
            {p.folder && <button className="zc-icon-btn" onClick={p.resetFolder} aria-label={t("pdfTools.beside")}><X size={14}/></button>}
          </div>
          <p className="text-[12px] leading-relaxed text-text-secondary">{t(`pdfTools.${p.action}Hint`)}</p>
        </>}
        {p.hasRange && !pagesFit(p.pages, p.inspection?.page_count) &&
          <p className="text-[12px] text-danger" role="alert">{t("pdfTools.outOfRange", { total: p.inspection?.page_count })}</p>}
        {p.error && <p className="break-words text-[12px] text-danger" role="alert">{p.error}</p>}
        <footer className="flex justify-end gap-2 border-t border-border-subtle pt-3">
          <button className="zc-btn zc-btn-ghost" onClick={onClose}>{t("common.cancel")}</button>
          <button className="zc-btn zc-btn-primary" disabled={!p.canSubmit} onClick={p.submit}>{t("rail.convert")}</button>
        </footer>
      </fieldset>
    </dialog>
  );
}
