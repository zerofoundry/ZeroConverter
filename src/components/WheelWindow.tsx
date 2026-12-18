import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { closeWheel, failWheel, focusWheel, setWheelRegion, loadWheel, notifyQueue, watchOpenings, watchPointer, withinTime, type WheelDocument, type WheelPointer } from "../application/desktopWheel";
import { PdfDialog } from "./PdfDialog";
import { ConversionWheel } from "./wheel/ConversionWheel";

/** The wheel window lives on between openings. Each opening gets a fresh wheel. */
export function WheelHost() {
  const [opened, setOpened] = useState<number | null>(null);
  useEffect(() => watchOpenings(setOpened, () => setOpened(null)), []);
  return opened === null ? null : <WheelWindow key={opened} />;
}

function WheelWindow() {
  const { t } = useTranslation();
  const [model, setModel] = useState<Awaited<ReturnType<typeof loadWheel>>>();
  const [choosing, setChoosing] = useState(false);
  const [document, setDocument] = useState<WheelDocument>();
  const chosen = useRef(false);
  const listeners = useRef(new Set<(event: WheelPointer) => void>());
  useEffect(() => watchPointer(event => {
    // A drag that ended anywhere but on a format closes the wheel.
    if (event.kind === "end") {
      setTimeout(() => { if (!chosen.current) closeWheel(); }, 500);
      return;
    }
    for (const listen of listeners.current) listen(event);
  }), []);
  useEffect(() => {
    let live = true;
    const cancel = () => { if (live) closeWheel(); };
    window.addEventListener("blur", cancel);
    void withinTime(loadWheel()).then(result => {
      window.removeEventListener("blur", cancel);
      if (live) {
        const request = result.items.length === 1 && result.document(result.items[0].id);
        if (request) setDocument(request);
        else setModel(result);
      }
    }, () => { if (live) void failWheel(); });
    return () => {
      live = false;
      window.removeEventListener("blur", cancel);
    };
  }, []);
  // A dialog needs the whole window again.
  useEffect(() => { if (document) setWheelRegion([]); }, [document]);
  if (document) return <PdfDialog initial={document.inputs} locked={document.action} format={document.format}
    onClose={closeWheel} onSubmitted={() => {notifyQueue(); closeWheel();}}/>;
  if (choosing) return null;
  if (!model) return <button type="button" className="zc-wheel-loading" onClick={closeWheel}>{t("common.checking")}</button>;
  return <ConversionWheel title={model.title} subtitle={model.subtitle} items={model.items} anchor={model.anchor}
    stacked={model.stacked} hoverDelay={model.prefs.delay} onShape={setWheelRegion}
    external={handler => {
      const forward = (event: WheelPointer) => {
        if (event.kind !== "end") handler(event.kind, { x: event.x, y: event.y });
      };
      listeners.current.add(forward);
      return () => { listeners.current.delete(forward); };
    }} animation={model.prefs.animation} labels={{back:t("wheel.back"),options:t("rail.options"),hold:t(model.prefs.delay ? "wheel.hover" : "wheel.hold"),
      cancel:t("common.cancel"),targets:t("rail.convertTo")}}
    onCancel={closeWheel}
    onChoose={id => {
      chosen.current = true;
      const request = model.document(id);
      if (request) {
        if (model.drag) focusWheel();
        setDocument(request);
        return;
      }
      setChoosing(true);
      void model.run(id).then(closeWheel,failWheel);
    }}
  />;
}
