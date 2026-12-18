import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { closeWheel, failWheel, loadWheel, notifyQueue, watchOpenings, withinTime, type WheelDocument } from "../application/desktopWheel";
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
  if (document) return <PdfDialog initial={document.inputs} locked={document.action} format={document.format}
    onClose={closeWheel} onSubmitted={() => {notifyQueue(); closeWheel();}}/>;
  if (choosing) return null;
  if (!model) return <button type="button" className="zc-wheel-loading" onClick={closeWheel}>{t("common.checking")}</button>;
  return <ConversionWheel title={model.title} subtitle={model.subtitle} items={model.items} anchor={model.anchor}
    stacked={model.stacked} hoverDelay={model.prefs.delay} animation={model.prefs.animation} labels={{back:t("wheel.back"),options:t("rail.options"),hold:t(model.prefs.delay ? "wheel.hover" : "wheel.hold"),
      cancel:t("common.cancel"),targets:t("rail.convertTo")}}
    onCancel={closeWheel}
    onChoose={id => {
      const request = model.document(id);
      if (request) { setDocument(request); return; }
      setChoosing(true);
      void model.run(id).then(closeWheel,failWheel);
    }}
  />;
}
