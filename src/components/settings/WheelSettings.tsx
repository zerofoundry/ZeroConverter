import { useEffect, useRef, useState, type ComponentType, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useAppCapabilities } from "../../application/capabilitiesStore";
import { assignSlot, defaultWheel, loadPreferences, wheelFormats, wheelKey, type WheelPreferences } from "../../application/quickTargets.mjs";
import { shortcutOf } from "../../application/shortcut.mjs";
import { useWheelShortcuts, type ShortcutSlot } from "../../application/wheelShortcuts";

const directions = ["↑","↗","↘","↓","↙"];

/** The settings dialog's own row and switch, so every page looks the same. */
interface Parts {
  Row: ComponentType<{ title: string; description?: string; control: ReactNode; htmlFor?: string; dimmed?: boolean }>;
  Switch: ComponentType<{ id: string; checked: boolean; onChange: (v: boolean) => void }>;
}

function ShortcutRows({ Row, Switch }: Parts) {
  const { t } = useTranslation();
  const { status, recording, setRecording, save, error } = useWheelShortcuts();
  const button = useRef<HTMLButtonElement>(null);
  useEffect(() => { if (recording) button.current?.focus(); }, [recording]);
  if (!status) return null;
  const rows: Array<{ slot: ShortcutSlot; label: string; ok: boolean }> = [
    { slot: "files", label: t("wheel.filesKey"), ok: status.files_ok },
    { slot: "clipboard", label: t("wheel.clipboardKey"), ok: status.clipboard_ok },
  ];
  return <>
    <Row htmlFor="set-wheel" title={t("wheel.enabled")} description={t("wheel.enabledHint")}
      control={<Switch id="set-wheel" checked={status.enabled} onChange={enabled => save({ enabled })} />} />
    {rows.map(({ slot, label, ok }) => {
      const active = recording === slot;
      const note = active ? t("wheel.pressHint") : status.enabled && !ok ? t("native.wheel.conflict") : undefined;
      return <Row key={slot} title={label} description={note} dimmed={!status.enabled} control={
        <button type="button" ref={active ? button : undefined} disabled={!status.enabled}
          aria-label={label + ": " + status[slot]}
          className={"min-w-32 rounded-control border px-3 py-1.5 text-center text-[13px] " +
            (active ? "border-accent bg-surface-3" : note ? "border-danger bg-surface-2" : "border-border-layout bg-surface-2 hover:bg-surface-3")}
          onClick={() => setRecording(active ? null : slot)}
          onBlur={() => { if (active) setRecording(null); }}
          onKeyDown={e => {
            if (!active || e.key === "Tab") return;
            e.preventDefault();
            e.stopPropagation();
            if (e.key === "Escape") { setRecording(null); return; }
            const keys = shortcutOf(e.nativeEvent);
            if (!keys) return;
            setRecording(null);
            const other = slot === "files" ? "clipboard" : "files";
            // Choosing the other row's keys swaps the two.
            save(keys === status[other] ? { [slot]: keys, [other]: status[slot] } : { [slot]: keys });
          }}>
          <kbd className="font-sans" dir={active ? undefined : "ltr"}>
            {active ? t("wheel.press") : status[slot].split("+").join(" + ")}
          </kbd>
        </button>} />;
    })}
    {error && <p role="alert" className="py-2 text-[12px] text-danger">{error}</p>}
  </>;
}

export function WheelSettings({ Row, Switch }: Parts) {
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
    <ShortcutRows Row={Row} Switch={Switch} />
    <Row htmlFor="set-wheel-delay" title={t("wheel.delay")} control={
      <select id="set-wheel-delay" className="zc-field !w-auto" value={prefs.delay} onChange={e=>save({delay:Number(e.target.value)})}>
        {[150,200,300,450,0].map(ms=><option key={ms} value={ms}>{ms ? ms+" ms" : t("wheel.manual")}</option>)}
      </select>} />
    {(["animation","hints"] as const).map(key=><Row key={key} htmlFor={"set-wheel-"+key} title={t(key === "animation" ? "wheel.animation" : "wheel.hints")}
      control={<Switch id={"set-wheel-"+key} checked={prefs[key]} onChange={value=>save({[key]:value})} />} />)}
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
