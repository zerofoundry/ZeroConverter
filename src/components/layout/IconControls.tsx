import { Crop, Scaling } from "lucide-react";
import { useTranslation } from "react-i18next";
import type { RailModule, RailIntent } from "./railModel";
export function IconControls({
  model: m,
  onIntent,
  disabled,
}: {
  model: Extract<RailModule, { id: "icon" }>;
  onIntent: (intent: RailIntent) => void;
  disabled: boolean;
}) {
  const { t } = useTranslation();
  return (
    <fieldset disabled={disabled} className="space-y-2">
      <legend className="mb-2 text-[12px] text-text-secondary">{t("inspector.size")} · px</legend>
      <div className="grid grid-cols-4 gap-1">
        {m.sizes.map((size) => (
          <button
            type="button"
            key={size}
            className="zc-chip"
            aria-pressed={m.size === size}
            onClick={() => onIntent({ type: "size", size })}
          >
            {size}
          </button>
        ))}
      </div>
      <div className="grid grid-cols-2 gap-2 pt-1">
        {[false, true].map((crop) => (
          <button
            key={String(crop)}
            className="zc-frame"
            aria-pressed={crop === m.crop}
            onClick={() => onIntent({ type: "crop", spec: m.spec, crop })}
          >
            {m.preview ? (
              <img src={m.preview} alt="" className={crop ? "object-cover" : "object-contain"} />
            ) : crop ? (
              <Crop size={20} />
            ) : (
              <Scaling size={20} />
            )}
            {t(crop ? "studio.crop" : "studio.fit")}
          </button>
        ))}
      </div>
    </fieldset>
  );
}
