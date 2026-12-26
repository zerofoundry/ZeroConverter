import type { TargetRow } from "../../application/batchTargets.mjs";
import { X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { PendingFile } from "../../application/converterStore";
import { FileTypeIcon } from "../common/FileTypeIcon";
import { useThumbnail } from "../../application/thumbnailService";

interface ManifestCardProps {
  file: PendingFile;
  target?: TargetRow;
  checked: boolean;
  onCheck: () => void;
  onTarget: (target: string) => void;
  isSelected: boolean;
  onSelect: (id: string) => void;
  onRemove: (id: string) => void;
  /** While a submission is under way the file cannot be removed. */
  removeDisabled?: boolean;
}

const formatSize = (bytes: number) => {
  if (bytes === 0) return "";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
};

export function ManifestCard({
  file,
  isSelected,
  onSelect,
  onRemove,
  removeDisabled,
  target,
  checked,
  onCheck,
  onTarget,
}: ManifestCardProps) {
  const { t } = useTranslation();
  const thumbnail = useThumbnail(file.kind === "image" ? file.path : undefined);
  const error = file.status === "Unsupported" || file.status === "Error";
  return (
    <div className="zc-file-row" data-active={isSelected}>
      <input
        type="checkbox"
        className="zc-check"
        checked={checked}
        onChange={onCheck}
        disabled={!target || removeDisabled}
        aria-label={t("studio.mark", { name: file.name })}
      />
      <button
        type="button"
        className="flex min-w-0 flex-1 items-center gap-3 text-start"
        aria-pressed={isSelected}
        aria-label={t("queue.selectFile", { name: file.name })}
        onClick={() => onSelect(file.id)}
      >
        <span className="grid h-9 w-9 shrink-0 place-items-center overflow-hidden rounded-control bg-subtle">
          {thumbnail ? (
            <img src={thumbnail} alt="" className="h-full w-full object-cover" />
          ) : (
            <FileTypeIcon kind={file.kind} className="h-5 w-5 text-text-tertiary" />
          )}
        </span>
        <span className="min-w-0">
          <span className="block truncate text-[12px] font-medium" dir="auto" title={file.name}>
            {file.name}
          </span>
          <span className={"block truncate text-[11px] " + (error ? "text-danger" : "text-text-tertiary")}>
            {error
              ? t(file.status === "Unsupported" ? "status.notSupported" : "status.cantBeRead")
              : file.status === "Idle"
                ? t("common.checking")
                : [file.extension.toUpperCase(), formatSize(file.sizeBytes)].filter(Boolean).join(" · ")}
          </span>
        </span>
      </button>
      {target && (
        <select
          className="zc-field zc-row-target"
          data-custom={!!file.targetOverride}
          value={file.targetOverride ?? ""}
          aria-label={file.name + " · " + t("rail.outputFormat")}
          disabled={removeDisabled}
          onChange={(e) => onTarget(e.target.value)}
        >
          <option value="">
            {t("studio.default")} · {target.base.toUpperCase() || "—"}
          </option>
          {target.allowed.map((fmt) => (
            <option value={fmt} key={fmt}>
              {fmt.toUpperCase()}
            </option>
          ))}
        </select>
      )}
      <button
        className="zc-icon-btn"
        aria-label={t("queue.remove", { name: file.name })}
        disabled={removeDisabled}
        onClick={() => onRemove(file.id)}
      >
        <X size={14} />
      </button>
    </div>
  );
}
