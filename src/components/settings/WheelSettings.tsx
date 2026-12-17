import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useAppCapabilities } from "../../application/capabilitiesStore";
import { assignSlot, defaultWheel, loadPreferences, wheelFormats, wheelKey, type WheelPreferences } from "../../application/quickTargets.mjs";

const directions = ["↑","↗","↘","↓","↙"];

export function WheelSettings() {
  const { t } = useTranslation();
  const { capabilities } = useAppCapabilities();
  const formats = wheelFormats(capabilities);
  const [prefs, setPrefs] = useState(loadPreferences);
  const [failed, setFailed] = useState(false);
  function save(patch: Partial<WheelPreferences>) {
    const next = { ...prefs, ...patch };
    try {
      localStorage.setItem(wheelKey, JSON.stringify(next));
      setPrefs(next);
      setFailed(false);
    } catch { setFailed(true); }
  }

  return <section className="text-[13px] text-text-primary">
    <label className="flex items-center justify-between gap-3 border-b border-border-layout py-3">
      {t("wheel.delay")}
      <select className="zc-field !w-auto" value={prefs.delay} onChange={e=>save({delay:Number(e.target.value)})}>
        {[150,200,300,450,0].map(ms=><option key={ms} value={ms}>{ms ? ms+" ms" : t("wheel.manual")}</option>)}
      </select>
    </label>
    {(["animation","hints"] as const).map(key=><label key={key} className="flex items-center justify-between gap-3 border-b border-border-layout py-3">
      {key === "animation" ? t("wheel.animation") : t("wheel.hints")}
      <input type="checkbox" checked={prefs[key]} onChange={e=>save({[key]:e.target.checked})} />
    </label>)}
    <p className="mt-4 mb-2 text-[12px] text-text-secondary">{t("wheel.layout")}</p>
    <div dir="ltr" className="grid grid-cols-2 gap-2">
      {directions.map((dir,i)=><label key={dir} className="flex items-center gap-2">
        <span className="w-7 text-center text-lg">{dir}</span>
        <select className="zc-field min-w-0 flex-1" disabled={!formats.length} aria-label={t("rail.outputFormat")+" "+dir}
          value={prefs.slots[i]} onChange={e=>save({slots:assignSlot(prefs.slots,i,e.target.value)})}>
          {formats.map(id=><option key={id} value={id}>{id==="webp"?"WebP":id.toUpperCase()}</option>)}
        </select>
      </label>)}
      <div className="flex items-center gap-2 text-text-secondary"><span className="w-7 text-center text-lg">↖</span>{t("wheel.more")}</div>
    </div>
    <button type="button" className="mt-4 rounded-control border border-border-layout bg-surface-2 px-3 py-2 hover:bg-surface-3"
      onClick={()=>save(defaultWheel)}>{t("wheel.restore")}</button>
    {failed && <p role="alert">{t("wheel.saveError")}</p>}
  </section>;
}
