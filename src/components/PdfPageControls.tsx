import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { pageSet, rangeText } from "../application/pageRange.mjs";
import { pagesFit } from "../application/usePdfTools";

/** Past this many pages a row of numbers helps less than typing. */
const MOST_CHIPS = 500;
export const DPI_PRESETS = ["72", "150", "300"];

type Pages = { pages: string; setPages: (v: string) => void; total: number | null | undefined; required: boolean; field: string };

/**
 * Pages to use, picked with the mouse: click a number, or press and sweep
 * across several. The text field stays for typing a range.
 */
export function PagePicker({ pages, setPages, total, required, field }: Pages) {
  const { t } = useTranslation();
  // While a sweep is on: where it began, whether it adds or removes pages,
  // and the pages before it. Every page between its start and the pointer
  // follows, so a quick sweep skips none.
  const sweep = useRef<{ from: number; on: boolean; before: Set<number> } | null>(null);
  const chosen = total ? pageSet(pages, total) : new Set<number>();
  const apply = (before: Set<number>, from: number, to: number, on: boolean) => {
    const next = new Set(before);
    for (let n = Math.min(from, to); n <= Math.max(from, to); n++) {
      if (on) next.add(n); else next.delete(n);
    }
    setPages(rangeText(next));
  };
  const stop = () => { sweep.current = null; };
  return (
    <div className="flex min-w-0 flex-1 flex-col gap-1">
      <label className="flex flex-col gap-1">{t("pdfTools.pages")}
        <input dir="ltr" className={field} value={pages} required={required}
          onChange={e => setPages(e.target.value)} placeholder={required ? "1, 3-5" : t("pdfTools.all")}/>
      </label>
      {!!total && total <= MOST_CHIPS &&
        <div role="group" aria-label={t("pdfTools.pages")} dir="ltr" onPointerUp={stop} onPointerLeave={stop}
          className="flex max-h-28 flex-wrap gap-1 overflow-auto select-none">
          {Array.from({ length: total }, (_, i) => i + 1).map(n =>
            <button key={n} type="button" aria-pressed={chosen.has(n)}
              className="h-7 min-w-7 rounded-control border border-border-subtle px-1 text-[12px] tabular-nums text-text-secondary hover:bg-surface-2 aria-pressed:border-accent aria-pressed:bg-accent aria-pressed:text-text-on-accent"
              onPointerDown={e => {
                if (e.button !== 0) return;
                e.currentTarget.releasePointerCapture(e.pointerId);
                sweep.current = { from: n, on: !chosen.has(n), before: chosen };
                apply(chosen, n, n, sweep.current.on);
              }}
              onPointerEnter={e => {
                const s = sweep.current;
                if (s && e.buttons & 1) apply(s.before, s.from, n, s.on);
              }}
              // Pointer presses are handled above; this is Enter or Space.
              onClick={e => { if (e.detail === 0) apply(chosen, n, n, !chosen.has(n)); }}>
              {n}
            </button>)}
        </div>}
      {!pagesFit(pages, total) && <p className="text-[12px] text-danger" role="alert">{t("pdfTools.outOfRange", { total })}</p>}
    </div>
  );
}

/** Resolution as three common choices, with the field for any other. */
export function DpiPicker({ dpi, setDpi, field }: { dpi: string; setDpi: (v: string) => void; field: string }) {
  return (
    <div className="flex flex-col gap-1">DPI
      <div className="flex items-center gap-1">
        {DPI_PRESETS.map(v =>
          <button key={v} type="button" aria-pressed={dpi === v} onClick={() => setDpi(v)}
            className="h-8 min-w-10 rounded-control border border-border-subtle px-2 text-[12px] tabular-nums text-text-secondary hover:bg-surface-2 aria-pressed:border-accent aria-pressed:bg-accent aria-pressed:text-text-on-accent">
            {v}
          </button>)}
        <input aria-label="DPI" className={field + " w-20"} type="number" min="1" max="600" value={dpi} onChange={e => setDpi(e.target.value)}/>
      </div>
    </div>
  );
}
