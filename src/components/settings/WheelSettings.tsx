import { useEffect, useRef, useState, type ComponentType, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useAppCapabilities } from "../../application/capabilitiesStore";
import { assignSlot, defaultWheel, delays, loadPreferences, sizes, wheelFormats, wheelKey, type WheelPreferences } from "../../application/quickTargets.mjs";

import { dragKeyOf, shortcutOf } from "../../application/shortcut.mjs";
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
  const rows: Array<{ slot: ShortcutSlot; label: string; hint: string; ok: boolean }> = [
    { slot: "drag", label: t("wheel.dragKey"), hint: t("wheel.dragHint"), ok: true },
    { slot: "files", label: t("wheel.filesKey"), hint: t("wheel.filesHint"), ok: status.files_ok },
    { slot: "clipboard", label: t("wheel.clipboardKey"), hint: t("wheel.clipboardHint"), ok: status.clipboard_ok },
  ];
  const mouse = ["middle", "x1", "x2", ""] as const;
  const mouseLabel = { middle: t("wheel.mouseMiddle"), x1: t("wheel.mouseBack"), x2: t("wheel.mouseForward"), "": t("wheel.off") };
  const shown = (keys: string) => keys ? keys.split("+").join(" + ") : t("wheel.off");
  return <>
    <Row htmlFor="set-wheel" title={t("wheel.enabled")} description={t("wheel.enabledHint")}
      control={<Switch id="set-wheel" checked={status.enabled} onChange={enabled => save({ enabled })} />} />
    <Row htmlFor="set-wheel-mouse" title={t("wheel.mouse")} description={t("wheel.mouseHint")} dimmed={!status.enabled} control={
      <select id="set-wheel-mouse" className="zc-field !w-auto" disabled={!status.enabled} value={status.mouse}
        onChange={e => save({ mouse: e.target.value })}>
        {mouse.map(id => <option key={id} value={id}>{mouseLabel[id]}</option>)}
      </select>} />
    {rows.map(({ slot, label, hint, ok }) => {
      const active = recording === slot;
      const taken = status.enabled && !!status[slot] && !ok;
      const note = active ? t(slot === "drag" ? "wheel.dragPressHint" : "wheel.pressHint") : taken ? t("native.wheel.conflict") : hint;
      return <Row key={slot} title={label} description={note} dimmed={!status.enabled} control={
        <button type="button" ref={active ? button : undefined} disabled={!status.enabled}
          aria-label={label + ": " + shown(status[slot])}
          className={"min-w-32 rounded-control border px-3 py-1.5 text-center text-[13px] " +
            (active ? "border-accent bg-surface-3" : taken ? "border-danger bg-surface-2" : "border-border-layout bg-surface-2 hover:bg-surface-3")}
          onClick={() => setRecording(active ? null : slot)}
          onBlur={() => { if (active) setRecording(null); }}
          onKeyDown={e => {
            if (!active || e.key === "Tab") return;
            e.preventDefault();
            e.stopPropagation();
            if (e.key === "Escape") { setRecording(null); return; }
            // Backspace or Delete turns this way of opening off.
            if (e.key === "Backspace" || e.key === "Delete") { setRecording(null); save({ [slot]: "" }); return; }
            const keys = slot === "drag" ? dragKeyOf(e.nativeEvent) : shortcutOf(e.nativeEvent);
            if (!keys) return;
            setRecording(null);
            if (slot === "drag") { save({ drag: keys }); return; }
            const other = slot === "files" ? "clipboard" : "files";
            // Choosing the other row's keys swaps the two.
            save(keys === status[other] ? { [slot]: keys, [other]: status[slot] } : { [slot]: keys });
          }}>
          <kbd className="font-sans" dir={active ? undefined : "ltr"}>
            {active ? t("wheel.press") : shown(status[slot])}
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
  // A word about the instant submenus, for as long as one is chosen.
  const joke = prefs.delay >= 0 && prefs.delay <= 50;
  const pickDelay = (delay: number) => save({ delay });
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
    <Row htmlFor="set-wheel-delay" title={t("wheel.delay")} description={joke ? t("wheel.fastJoke") : undefined} control={
      <select id="set-wheel-delay" className="zc-field !w-auto" value={prefs.delay} onChange={e=>pickDelay(Number(e.target.value))}>
        {delays.map(ms=><option key={ms} value={ms}>{ms >= 0 ? ms+" ms" : t("wheel.manual")}</option>)}
      </select>} />
    <Row htmlFor="set-wheel-size" title={t("wheel.size")} control={
      <select id="set-wheel-size" className="zc-field !w-auto" value={prefs.size} onChange={e=>save({ size: Number(e.target.value) })}>
        {sizes.map(size=><option key={size} value={size}>{t(`wheel.sizes.${size}`)}</option>)}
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
