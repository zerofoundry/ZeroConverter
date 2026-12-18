import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { closeWheel, failWheel, focusWheel, giveUp, setWheelRegion, watchDialogRegion, loadWheel, notifyQueue, watchOpenings, watchPointer, withinTime, type WheelDocument, type WheelPointer } from "../application/desktopWheel";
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
  const depth = useRef(0);
  const listeners = useRef(new Set<(event: WheelPointer) => void>());
  useEffect(() => {
    let timer = 0;
    const stop = watchPointer(event => {
      // A drag that ended anywhere but on a format closes the wheel. One that
      // opened a submenu waits there for a click.
      if (event.kind === "end") {
        timer = window.setTimeout(() => {
          if (chosen.current) return;
          if (depth.current > 0) focusWheel();
          else closeWheel();
        }, 500);
        return;
      }
      for (const listen of listeners.current) listen(event);
    });
    return () => { clearTimeout(timer); stop(); };
  }, []);
  useEffect(() => {
    let live = true;
    const cancel = () => { if (live) closeWheel(); };
    window.addEventListener("blur", cancel);
    void withinTime(loadWheel()).then(result => {
      window.removeEventListener("blur", cancel);
      if (live) {
        const request = result.items.length === 1 && result.document(result.items[0].id);
        if (request) {
          // Its only choice is a dialog: the end of a drag must not close it,
          // and a wheel opened during a drag has no focus yet.
          chosen.current = true;
          if (result.drag) focusWheel();
          setDocument(request);
        } else setModel(result);
      }
    }, error => { if (live) giveUp(error); });
    return () => {
      live = false;
      window.removeEventListener("blur", cancel);
    };
  }, []);
  // A dialog shows itself and nothing around it.
  useLayoutEffect(() => {
    const dialog = document && window.document.querySelector("dialog.zc-dialog");
    return dialog ? watchDialogRegion(dialog) : undefined;
  }, [document]);
  // Most wheels load within a few frames: say "Checking" only for a slow one.
  const [slow, setSlow] = useState(false);
  const pill = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const timer = setTimeout(() => setSlow(true), 400);
    return () => clearTimeout(timer);
  }, []);
  useLayoutEffect(() => {
    if (slow && !model && !document && pill.current) setWheelRegion([{ round: false, rect: pill.current.getBoundingClientRect() }]);
  }, [slow, model, document]);
  if (document) return <PdfDialog initial={document.inputs} locked={document.action} format={document.format}
    onClose={closeWheel} onSubmitted={() => {notifyQueue(); closeWheel();}}/>;
  if (choosing) return null;
  if (!model) return slow ? <button ref={pill} type="button" className="zc-wheel-loading" onClick={closeWheel}>{t("common.checking")}</button> : null;
  return <ConversionWheel title={model.title} subtitle={model.subtitle} items={model.items} anchor={model.anchor}
    stacked={model.stacked} scale={model.prefs.size / 100} onDepth={n => { depth.current = n; }} hoverDelay={model.prefs.delay < 0 ? 0 : Math.max(1, model.prefs.delay)} onShape={setWheelRegion}
    external={handler => {
      const forward = (event: WheelPointer) => {
        if (event.kind !== "end") handler(event.kind, { x: event.x, y: event.y });
      };
      listeners.current.add(forward);
      return () => { listeners.current.delete(forward); };
    }} animation={model.prefs.animation} labels={{back:t("wheel.back"),options:t("rail.options"),hold:t(model.prefs.delay < 0 ? "wheel.hold" : "wheel.hover"),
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
      // A folder picker or a prompt may follow: nothing of the wheel may catch clicks meanwhile.
      setWheelRegion([]);
      void model.run(id).then(closeWheel,failWheel);
    }}
  />;
}
