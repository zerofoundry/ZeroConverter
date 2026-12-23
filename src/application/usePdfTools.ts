import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { pdfGateway } from "../platform/tauri/pdfGateway";
import { confirmAction, pickInputFiles, pickOutputDirectory } from "../platform/tauri/dialogGateway";
import type { PdfAction, PdfCapabilities, PdfInspection } from "./pdfTypes";
import { formatSize } from "./converterStore";

export const fileName = (path: string) => path.split(/[\\/]/).pop() || path;
/** Whether every page a range names exists in a document of `total` pages. */
export const pagesFit = (pages: string, total: number | null | undefined) =>
  !total || (pages.match(/\d+/g) ?? []).every(n => +n >= 1 && +n <= total);
export const onlyPdfs = (paths: string[]) => paths.length > 0 && paths.every(p => /\.pdf$/i.test(p));

export function usePdfTools(initial: string[], onSubmitted: (id: string) => void, locked?: PdfAction, output = "png") {
  const { t } = useTranslation();
  const [caps, setCaps] = useState<PdfCapabilities>();
  const [action, setAction] = useState<PdfAction>(() =>
    locked ?? (onlyPdfs(initial) ? initial.length > 1 ? "merge" : "render" : "images"));
  const [images, setImages] = useState(onlyPdfs(initial) ? [] : initial);
  const [documents, setDocuments] = useState(onlyPdfs(initial) ? initial : []);
  const [format, setFormat] = useState(output);
  const [dpi, setDpi] = useState("150");
  const [pages, setPages] = useState("");
  const [folder, setFolder] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [inspection, setInspection] = useState<PdfInspection>();
  const lock = useRef(false);
  const pdf = action !== "images";
  const inputs = pdf ? documents : images;
  const setInputs = pdf ? setDocuments : setImages;
  const many = !pdf || action === "merge";
  const hasRange = ["render", "extract", "text"].includes(action);
  const rendering = action === "render";
  const available = !!caps?.actions.includes(action);
  const wrongCount = !many && inputs.length > 1;
  const canSubmit = available && !!inspection && !busy && !wrongCount &&
    (action !== "merge" || inputs.length >= 2) &&
    (action !== "extract" || !!pages.trim()) &&
    (!hasRange || pagesFit(pages, inspection?.page_count)) &&
    (!rendering || (Number.isInteger(+dpi) && +dpi >= 1 && +dpi <= 600));

  useEffect(() => {
    let live = true;
    pdfGateway.capabilities().then(result => {
      if (live) setCaps(result);
    }).catch(e => { if (live) setError(String(e)); });
    return () => { live = false; };
  }, []);

  useEffect(() => {
    if (!available || !inputs.length) return;
    let live = true;
    pdfGateway.inspect(inputs, pdf).then(info => {
      if (live) setInspection(info);
    }).catch(e => { if (live) setError(String(e)); });
    return () => { live = false; };
  }, [available, inputs, pdf]);

  function replace(next: string[]) {
    setInspection(undefined);
    setError("");
    if (pdf && next[0] !== inputs[0]) setPages("");
    setInputs(next);
  }
  function choose(next: PdfAction) {
    if (next === action) return;
    if ((next !== "images") !== pdf) setInspection(undefined);
    setAction(next);
    if ((next !== "images") !== pdf || inspection) setError("");
  }
  function move(index: number, by: number) {
    const next = [...inputs];
    next.splice(index + by, 0, ...next.splice(index, 1));
    replace(next);
  }
  function drop(paths: string[]) {
    if (lock.current || locked || !paths.length) return;
    const nextPdf = onlyPdfs(paths);
    setError("");
    setInspection(undefined);
    if (nextPdf) {
      const next = action === "merge" ? documents.concat(paths) : paths;
      if (next[0] !== documents[0]) setPages("");
      setDocuments(next);
      if (next.length > 1) setAction("merge");
      else if (!pdf) setAction("render");
    } else {
      // PDFs in a mixed drop are not pictures for a new PDF.
      setImages(prev => prev.concat(paths.filter(p => !onlyPdfs([p]))));
      setAction("images");
    }
  }
  async function run(work: () => Promise<void>) {
    if (lock.current) return;
    lock.current = true;
    setBusy(true);
    setError("");
    try { await work(); }
    catch (e) { setError(String(e)); }
    finally { lock.current = false; setBusy(false); }
  }
  const pick = () => run(async () => {
    if (!caps) return;
    const files = await pickInputFiles([{ name: t(`pdfTools.${action}`), extensions: pdf ? ["pdf"] : caps.image_extensions }], many);
    if (files.length) replace(many ? inputs.concat(files) : files);
  });
  const destination = () => run(async () => {
    const selected = await pickOutputDirectory(t("dialog.selectOutput"));
    if (selected) setFolder(selected);
  });
  const submit = () => run(async () => {
    if (!canSubmit || !caps || !inspection) return;
    const large = inspection.bytes > caps.confirm_bytes;
    const size = formatSize(inspection.bytes);
    const what = inputs.length === 1 ? t("dialog.largeOne", { name: fileName(inputs[0]), size })
      : t("dialog.largeMany", { count: inputs.length, size });
    if (large && !await confirmAction(t("dialog.largeWarning", { what }),
      t("dialog.largeTitle"), t("rail.convert"), t("common.cancel"))) return;
    const id = await pdfGateway.submit({
      action, inputs, folder, pages: hasRange ? pages.trim() : "", confirm_large: large,
      ...(rendering ? { dpi: +dpi, format } : {}),
    });
    // The workspace stays open: the next drop starts a new list, not this one.
    setDocuments([]);
    setImages([]);
    setPages("");
    setInspection(undefined);
    onSubmitted(id);
  });
  return {
    caps, action, choose, inputs, many, wrongCount, hasRange, rendering, format, setFormat, dpi, setDpi,
    pages, setPages, folder, resetFolder: () => setFolder(null), busy, error, inspection, canSubmit, available,
    pick, destination, submit, move, drop, remove: (i: number) => replace(inputs.filter((_, index) => index !== i)),
    sort: () => replace([...inputs].sort((a, b) => fileName(a).localeCompare(fileName(b), undefined, { numeric: true }))),
  };
}
