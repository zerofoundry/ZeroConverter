import React from "react";
import { JobStatusDto, AppCapabilitiesDto } from "../../application/converterTypes";
import { Check, FolderOpen } from "lucide-react";
import { useTranslation } from "react-i18next";
import { getCachedThumbnail, useThumbnail } from "../../application/thumbnailService";
import { failureKeys } from "../../application/failureText.mjs";

interface QueueRowProps {
  job: JobStatusDto;
  isSelected: boolean;
  onSelect: (id: string) => void;
  onCancel: (id: string) => void;
  onReveal?: (jobId: string) => void | Promise<void>;
  capabilities: AppCapabilitiesDto;
}

const getStatusColor = (status: string) => {
  switch (status) {
    case "Running": return "text-text-secondary";
    case "Completed": return "text-success";
    case "Failed": return "text-danger";
    case "Cancelled": return "text-text-tertiary";
    default: return "text-text-secondary";
  }
};

const QueueRowInner: React.FC<QueueRowProps> = ({
  job,
  isSelected,
  onSelect,
  onCancel,
  onReveal,
  capabilities,
}) => {
  const { t } = useTranslation();
  const fileName = job.request.input_path.split(/[\\/]/).pop() || job.id;
  const inputExtension = job.request.input_path.split(/[\\/]/).pop()?.split(".").pop()?.toLowerCase() ?? "";
  const imageFamily = capabilities.families.find(f => f.family === "image");
  const isImage = imageFamily?.descriptors.some(d =>
    d.can_read && [d.canonical_extension, ...d.aliases].some(ext => ext.toLowerCase() === inputExtension)
  ) ?? false;
  const readableOutput = !job.output_is_folder && imageFamily?.descriptors.some(d =>
    d.id === job.request.output_format && d.can_read && d.can_write
  );

  const thumbnailPath = React.useMemo(() => {
    if (job.status === "Completed" && job.result?.output_path && readableOutput && !getCachedThumbnail(job.request.input_path)) {
      return job.result.output_path;
    }
    if (!isImage) return undefined;
    return job.request.input_path;
  }, [isImage, readableOutput, job.status, job.result?.output_path, job.request.input_path]);

  const thumbnail = useThumbnail(thumbnailPath);

  const isCompleted = job.status === "Completed";
  const isFailed = job.status === "Failed";
  const isCancelled = job.status === "Cancelled";
  const isTerminal = isCompleted || isFailed || isCancelled;
  const percent = isCompleted ? 100 : Math.max(0, Math.min(100, Math.round(job.progress.percent ?? 0)));
  const outputFileName = isCompleted && job.result?.output_path ? job.result.output_path.split(/[\\/]/).pop() : undefined;
  // A failure says what to do in the user's language; the engine's own
  // (English) message stays in the tooltip and the inspector.
  const advice = failureKeys(job.failure).advice;
  // What happened, in one line: terminal status wins over stale progress text.
  const detail = isCompleted
    ? outputFileName ?? t("status.done")
    : isFailed
      ? (advice ? t(advice) : job.failure?.message) || t("queue.conversionFailed")
      : isCancelled
        ? t("status.cancelled")
        : job.progress.message || job.progress.stage || t("queue.waiting");

  const reveal = () => {
    if (!onReveal) return;
    const result = onReveal(job.id);
    if (result instanceof Promise) result.catch(console.error);
  };

  return (
    <div
      onClick={() => onSelect(job.id)}
      onDoubleClick={() => { if (isCompleted && job.result?.output_path) reveal(); }}
      className={`group relative flex h-12 cursor-pointer items-center gap-3 border-b border-b-separator px-6 transition-colors duration-150 ${
        isSelected ? "bg-selected" : "hover:bg-hover"
      }`}
    >
      <div className="relative grid h-7 w-7 shrink-0 place-items-center overflow-hidden rounded-control bg-subtle">
        {thumbnail ? (
          <img src={thumbnail} className="h-full w-full object-cover" alt="" loading="lazy" decoding="async" />
        ) : (
          <span className="text-[9px] font-semibold uppercase text-text-tertiary">{inputExtension.slice(0, 4)}</span>
        )}
      </div>

      <button
        type="button"
        onClick={(e) => { e.stopPropagation(); onSelect(job.id); }}
        data-press="none"
        className="min-w-0 flex-1 text-start"
        aria-label={t("queue.selectJob", { name: fileName })}
      >
        <div className="truncate text-[12px] font-medium text-text-primary">{fileName}</div>
        <div
          className={`truncate text-[11px] ${isFailed ? "text-danger" : "text-text-tertiary"}`}
          title={isFailed && job.failure?.message ? `${detail}\n${job.failure.message}` : detail}
        >
          <span className="tabular-nums">{inputExtension.toUpperCase()} → {job.request.output_format.toUpperCase()}</span>
          {" · "}
          {detail}
        </div>
      </button>

      {/* Progress while it runs, a plain status word once it is over. */}
      {isTerminal ? (
        <span className={`flex w-24 shrink-0 items-center justify-end gap-1.5 text-[12px] ${getStatusColor(job.status)}`}>
          {isCompleted && <Check size={13} strokeWidth={2} aria-hidden="true" />}
          {isCompleted ? t("status.done") : isFailed ? t("status.failed") : t("status.cancelled")}
        </span>
      ) : (
        <div className="hidden w-40 shrink-0 items-center gap-2.5 md:flex">
          <div
            className="h-1 flex-1 overflow-hidden rounded-full bg-surface-3"
            role="progressbar"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={percent}
            aria-label={t("queue.progressFor", { name: fileName })}
          >
            <div className="h-full bg-accent-strong transition-[width] duration-200 ease-out" style={{ width: `${percent}%` }} />
          </div>
          <span className="w-8 text-end text-[12px] tabular-nums text-text-secondary">{percent}%</span>
        </div>
      )}

      <div className="flex w-[76px] shrink-0 justify-end">
        {!isTerminal && (
          <button
            type="button"
            onClick={(e) => { e.stopPropagation(); onCancel(job.id); }}
            className="zc-btn zc-btn-sm zc-btn-ghost opacity-0 focus-visible:opacity-100 group-hover:opacity-100"
            title={t("queue.stopFor", { name: fileName })}
            aria-label={t("queue.stopFor", { name: fileName })}
          >
            {t("queue.stop")}
          </button>
        )}
        {isCompleted && job.result?.output_path && (
          <button
            type="button"
            onClick={(e) => { e.stopPropagation(); reveal(); }}
            className="zc-btn zc-btn-sm zc-btn-ghost"
            title={t("queue.showInExplorer", { name: fileName })}
            aria-label={t("queue.showOutputFor", { name: fileName })}
          >
            <FolderOpen size={13} strokeWidth={1.75} aria-hidden="true" />
            {t("queue.show")}
          </button>
        )}
      </div>
    </div>
  );
};
// Everything the row shows: the progress text changes while the percent stays
// unknown (FFmpeg steps), and a failure or a result can arrive with the status.
export const QueueRow = React.memo(QueueRowInner, (prev, next) => {
  return (
    prev.job.id === next.job.id &&
    prev.job.output_is_folder === next.job.output_is_folder &&
    prev.job.status === next.job.status &&
    prev.job.progress.percent === next.job.progress.percent &&
    prev.job.progress.message === next.job.progress.message &&
    prev.job.progress.stage === next.job.progress.stage &&
    prev.job.failure === next.job.failure &&
    prev.job.result === next.job.result &&
    prev.isSelected === next.isSelected
  );
});
