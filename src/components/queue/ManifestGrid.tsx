import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Virtuoso } from "react-virtuoso";
import type { PendingFile } from "../../application/converterStore";
import { commonTargets, type TargetRows } from "../../application/batchTargets.mjs";
import { ManifestCard } from "./ManifestCard";

export interface AssignmentProps {
  targets: TargetRows;
  onTarget: (ids: ReadonlySet<string>, target: string) => void;
}

interface ManifestGridProps extends AssignmentProps {
  files: PendingFile[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  onRemove: (id: string) => void;
  onAddFiles: () => void;
  removeDisabled?: boolean;
}

export function ManifestGrid({
  files,
  selectedId,
  onSelect,
  onRemove,
  removeDisabled,
  targets,
  onTarget,
}: ManifestGridProps) {
  const { t } = useTranslation();
  const [marked, setMarked] = useState<ReadonlySet<string>>(new Set());
  // Assignment never affects a row hidden by the queue search.
  const visible = useMemo(() => files.filter((f) => targets.has(f.id)).map((f) => f.id), [files, targets]);
  const selected = useMemo(() => new Set(visible.filter((id) => marked.has(id))), [visible, marked]);
  useEffect(() => {
    if (selected.size !== marked.size) setMarked(selected);
  }, [selected, marked]);
  const formats = useMemo(() => commonTargets(targets, selected), [targets, selected]);
  const all = visible.length > 0 && selected.size === visible.length;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {visible.length > 1 && (
        <div className="flex h-10 shrink-0 items-center gap-3 px-6 text-[12px] text-text-secondary">
          <input
            type="checkbox"
            className="zc-check"
            checked={all}
            ref={(node) => {
              if (node) node.indeterminate = !all && !!selected.size;
            }}
            aria-label={t("studio.selectAll")}
            disabled={removeDisabled}
            onChange={() => setMarked(new Set(all ? [] : visible))}
          />
          {selected.size ? (
            <>
              <span className="min-w-0 flex-1 truncate">{t("common.fileCount", { count: selected.size })}</span>
              <select
                className="zc-field zc-row-target"
                value="?"
                disabled={removeDisabled}
                aria-label={t("studio.assign")}
                onChange={(e) => {
                  onTarget(selected, e.target.value);
                  setMarked(new Set());
                }}
              >
                <option value="?" disabled>
                  {t("studio.assign")}
                </option>
                <option value="">{t("studio.default")}</option>
                {formats.map((f) => (
                  <option key={f} value={f}>
                    {f.toUpperCase()}
                  </option>
                ))}
              </select>
            </>
          ) : (
            <span className="truncate text-[11px] text-text-tertiary">{t("studio.markHint")}</span>
          )}
        </div>
      )}
      <Virtuoso
        style={{ flex: 1, minHeight: 0 }}
        data={files}
        overscan={480}
        computeItemKey={(_, f) => f.id}
        itemContent={(_, file) => (
          <ManifestCard
            file={file}
            isSelected={file.id === selectedId}
            onSelect={onSelect}
            onRemove={onRemove}
            target={targets.get(file.id)}
            checked={selected.has(file.id)}
            removeDisabled={removeDisabled}
            onTarget={(target) => onTarget(new Set([file.id]), target)}
            onCheck={() => {
              const next = new Set(selected);
              if (!next.delete(file.id)) next.add(file.id);
              setMarked(next);
            }}
          />
        )}
      />
    </div>
  );
}
