import React from "react";
import { ChevronDown, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { filterOutputFormats } from "../../application/formatCatalog.mjs";

interface FormatPickerProps {
  options: string[];
  value: string;
  onChange: (format: string) => void;
  disabled: boolean;
  label: string;
}

/** Compact searchable picker; 40+ advertised formats do not expand the left rail. */
export const FormatPicker: React.FC<FormatPickerProps> = ({ options, value, onChange, disabled, label }) => {
  const { t } = useTranslation();
  const [search, setSearch] = React.useState("");

  const dialog = React.useRef<HTMLDialogElement>(null);
  const quick = [...new Set(["jpg", "png", "webp", "avif", ...options])]
    .filter((id) => options.includes(id))
    .slice(0, 4);
  const matching = [...filterOutputFormats(options, search)].sort((a, b) => a.localeCompare(b));

  const renderOption = (id: string) => (
    <button
      key={id}
      type="button"
      disabled={disabled}
      onClick={() => {
        onChange(id);
        dialog.current?.close();
      }}
      aria-pressed={value === id}
      aria-label={t(value === id ? "picker.optionSelected" : "picker.optionLabel", { format: id.toUpperCase() })}
      className="zc-chip"
    >
      {id.toUpperCase()}
    </button>
  );

  return (
    <div role="group" aria-label={label} className="space-y-2">
      <button
        type="button"
        className="zc-target-button"
        disabled={disabled || !options.length}
        aria-haspopup="dialog"
        aria-label={label + " · " + value.toUpperCase()}
        onClick={() => dialog.current?.showModal()}
      >
        <span className="grid gap-0.5 text-start">
          <span className="font-mono text-[15px] font-medium">{value.toUpperCase() || "—"}</span>
          <span className="text-[11px] text-text-tertiary">{t("studio.formats")}</span>
        </span>
        <ChevronDown size={16} />
      </button>
      {quick.length > 0 ? (
        <div className="grid grid-cols-4 gap-1">{quick.map(renderOption)}</div>
      ) : (
        <p className="text-[12px] text-warning">{t("picker.noRoute")}</p>
      )}
      <dialog
        ref={dialog}
        aria-label={label}
        className="zc-dialog m-auto w-[min(360px,94vw)] space-y-3 rounded-panel border border-border-subtle bg-surface-1 p-4 text-text-primary"
        onClick={(e) => {
          if (e.target === dialog.current) dialog.current.close();
        }}
        onClose={() => setSearch("")}
      >
        <div className="flex items-center justify-between">
          <h2 className="type-panel-header">{label}</h2>
          <button
            type="button"
            className="zc-icon-btn"
            aria-label={t("window.close")}
            onClick={() => dialog.current?.close()}
          >
            <X size={16} />
          </button>
        </div>
        {options.length > 0 && (
          <input
            type="search"
            autoComplete="off"
            spellCheck={false}
            value={search}
            disabled={disabled}
            onChange={(e) => setSearch(e.target.value)}
            placeholder={t("picker.searchPlaceholder")}
            aria-label={t("picker.searchLabel")}
            className="zc-field"
          />
        )}
        {options.length ? (
          <div className="space-y-2">
            {matching.length > 0 && <div className="grid grid-cols-4 gap-1">{matching.map(renderOption)}</div>}
            {!matching.length && <p className="text-[12px] text-text-tertiary">{t("picker.noMatch")}</p>}
          </div>
        ) : (
          <p className="text-[12px] text-warning">{t("picker.noRoute")}</p>
        )}
      </dialog>
    </div>
  );
};
