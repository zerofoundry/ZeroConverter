import React, { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Check, CircleAlert, Copy, Trash2, X } from "lucide-react";
import type { ActivityEntry, ReceiptTone } from "../../application/notifications";

interface ActivityDialogProps {
  open: boolean;
  onClose: () => void;
  entries: ActivityEntry[];
  onClear: () => void;
}

type Filter = "all" | "issues";

const TONE_ICON: Record<ReceiptTone, React.ReactNode> = {
  success: <Check size={14} strokeWidth={2} aria-hidden="true" />,
  warning: <CircleAlert size={14} strokeWidth={2} aria-hidden="true" />,
  failure: <X size={14} strokeWidth={2} aria-hidden="true" />,
};

const TONE_STYLE: Record<ReceiptTone, string> = {
  success: "bg-success-soft text-success border-success-border/60",
  warning: "bg-warning-soft text-warning border-warning-border/60",
  failure: "bg-danger-soft text-danger border-danger-border/60",
};

function formatTime(timestampMs: number, lang: string): string {
  if (!timestampMs) return "";
  try {
    return new Intl.DateTimeFormat(lang || undefined, {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    }).format(new Date(timestampMs));
  } catch {
    return new Date(timestampMs).toLocaleTimeString();
  }
}

function formatEntryForCopy(entry: ActivityEntry, lang: string): string {
  const time = formatTime(entry.timestamp_ms, lang);
  const prefix = time ? `[${time}] ` : "";
  return `${prefix}[${entry.tone.toUpperCase()}] ${entry.title}\n${entry.body}`;
}

export const ActivityDialog: React.FC<ActivityDialogProps> = ({
  open,
  onClose,
  entries,
  onClear,
}) => {
  const { t, i18n } = useTranslation();
  const ref = useRef<HTMLDialogElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const [filter, setFilter] = useState<Filter>("all");
  const [scrolled, setScrolled] = useState(false);
  const [copiedId, setCopiedId] = useState<number | "all" | null>(null);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (open && !dialog.open) dialog.showModal();
    if (!open && dialog.open) dialog.close();
  }, [open]);

  useEffect(() => {
    if (scrollRef.current) {
      scrollRef.current.scrollTop = 0;
    }
    setScrolled(false);
  }, [filter, open]);

  useEffect(
    () => () => {
      if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current);
    },
    [],
  );

  const issueCount = useMemo(
    () => entries.filter((e) => e.tone === "warning" || e.tone === "failure").length,
    [entries],
  );

  const visible = useMemo(
    () =>
      filter === "issues"
        ? entries.filter((e) => e.tone === "warning" || e.tone === "failure")
        : entries,
    [entries, filter],
  );

  const copyText = (text: string, marker: number | "all") => {
    if (!navigator.clipboard?.writeText) return;
    navigator.clipboard
      .writeText(text)
      .then(() => {
        setCopiedId(marker);
        if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current);
        copyTimerRef.current = setTimeout(() => {
          copyTimerRef.current = null;
          setCopiedId(null);
        }, 1600);
      })
      .catch(() => {});
  };

  return (
    <dialog
      ref={ref}
      onClose={onClose}
      onClick={(e) => e.target === ref.current && onClose()}
      className="zc-dialog m-auto h-[min(560px,86vh)] w-[min(680px,92vw)] overflow-hidden rounded-panel border border-border-subtle bg-surface-1 p-0 text-text-primary"
      aria-labelledby="activity-title"
    >
      <div className="flex h-full w-full flex-col overflow-hidden">
        <header
          className={`flex shrink-0 items-center justify-between gap-3 border-b ps-6 pe-4 py-4 transition-colors duration-150 ${
            scrolled ? "border-border-layout" : "border-transparent"
          }`}
        >
          <div className="flex min-w-0 items-center gap-3">
            <h2
              id="activity-title"
              className="truncate text-[17px] font-semibold tracking-[-0.01em]"
            >
              {t("activity.title")}
            </h2>
            <div className="flex items-center gap-1" role="tablist" aria-label={t("activity.title")}>
              <button
                type="button"
                role="tab"
                aria-selected={filter === "all"}
                onClick={() => setFilter("all")}
                className={`rounded-control px-2.5 py-1 text-[12px] font-medium transition-colors duration-150 ${
                  filter === "all"
                    ? "bg-surface-2 text-text-primary"
                    : "text-text-tertiary hover:bg-surface-2/60 hover:text-text-secondary"
                }`}
              >
                {t("activity.filterAll")} ({entries.length})
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={filter === "issues"}
                onClick={() => setFilter("issues")}
                className={`rounded-control px-2.5 py-1 text-[12px] font-medium transition-colors duration-150 ${
                  filter === "issues"
                    ? "bg-surface-2 text-text-primary"
                    : "text-text-tertiary hover:bg-surface-2/60 hover:text-text-secondary"
                }`}
              >
                {t("activity.filterIssues")} ({issueCount})
              </button>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1">
            {visible.length > 0 && (
              <button
                type="button"
                data-press
                onClick={() =>
                  copyText(
                    visible.map((e) => formatEntryForCopy(e, i18n.language)).join("\n\n"),
                    "all",
                  )
                }
                className="zc-btn zc-btn-sm zc-btn-ghost"
              >
                {copiedId === "all" ? (
                  <Check size={13} strokeWidth={2} aria-hidden="true" className="text-success" />
                ) : (
                  <Copy size={13} strokeWidth={1.75} aria-hidden="true" />
                )}
                {copiedId === "all" ? t("activity.copied") : t("activity.copyAll")}
              </button>
            )}
            {entries.length > 0 && (
              <button
                type="button"
                data-press
                onClick={onClear}
                className="zc-btn zc-btn-sm zc-btn-ghost"
              >
                <Trash2 size={13} strokeWidth={1.75} aria-hidden="true" />
                {t("activity.clear")}
              </button>
            )}
            <button
              type="button"
              onClick={onClose}
              data-press="icon"
              className="zc-icon-btn ms-1 shrink-0"
              aria-label={t("activity.close")}
            >
              <X size={16} strokeWidth={1.75} aria-hidden="true" />
            </button>
          </div>
        </header>

        <div
          ref={scrollRef}
          onScroll={(e) => setScrolled(e.currentTarget.scrollTop > 2)}
          className="min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-6 pb-6 pt-1"
        >
          {visible.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center py-12 text-center">
              <p className="text-[13px] font-medium text-text-secondary">
                {t("activity.emptyTitle")}
              </p>
              <p className="mt-1 max-w-[44ch] text-[12px] leading-relaxed text-text-tertiary">
                {t("activity.emptyBody")}
              </p>
            </div>
          ) : (
            <ul className="flex flex-col gap-2.5" aria-label={t("activity.title")}>
              {visible.map((entry) => (
                <li
                  key={entry.id}
                  className="rounded-panel border border-border-subtle bg-surface-2/40 p-3.5"
                >
                  <div className="flex items-start gap-3">
                    <span
                      className={`mt-0.5 grid h-6 w-6 shrink-0 place-items-center rounded-full border ${TONE_STYLE[entry.tone]}`}
                    >
                      {TONE_ICON[entry.tone]}
                    </span>
                    <div className="min-w-0 flex-1">
                      <div className="flex items-baseline justify-between gap-3">
                        <p className="min-w-0 break-words text-[13px] font-semibold text-text-primary select-text">
                          {entry.title}
                        </p>
                        <div className="flex shrink-0 items-center gap-1.5">
                          <span className="font-mono text-[11px] tabular-nums text-text-tertiary">
                            {formatTime(entry.timestamp_ms, i18n.language)}
                          </span>
                          <button
                            type="button"
                            data-press="icon"
                            onClick={() =>
                              copyText(formatEntryForCopy(entry, i18n.language), entry.id)
                            }
                            className="zc-icon-btn !h-6 !w-6"
                            title={copiedId === entry.id ? t("activity.copied") : t("activity.copy")}
                            aria-label={
                              copiedId === entry.id ? t("activity.copied") : t("activity.copy")
                            }
                          >
                            {copiedId === entry.id ? (
                              <Check size={13} strokeWidth={2} aria-hidden="true" className="text-success" />
                            ) : (
                              <Copy size={13} strokeWidth={1.75} aria-hidden="true" />
                            )}
                          </button>
                        </div>
                      </div>
                      <p className="mt-1 whitespace-pre-wrap break-words text-[12px] leading-relaxed text-text-secondary select-text">
                        {entry.body}
                      </p>
                    </div>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </div>
      </div>
    </dialog>
  );
};
