import { useLayoutEffect, useRef, useState } from "react";
import { ChevronLeft, ChevronRight, Maximize, X, ZoomIn, ZoomOut } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useThumbnail } from "../../application/thumbnailService";

export type ViewerImage = { path: string; name: string };
interface Props {
  images: ViewerImage[];
  start: number;
  onClose: () => void;
}

export function ImageViewer({ images, start, onClose }: Props) {
  const { t } = useTranslation();
  const dialog = useRef<HTMLDialogElement>(null);
  const [position, setPosition] = useState(start);
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const drag = useRef<{ x: number; y: number; id: number } | null>(null);
  const image = images[position];
  const small = useThumbnail(image.path, 512);
  const large = useThumbnail(image.path, 2048);
  const reset = () => {
    drag.current = null;
    setZoom(1);
    setPan({ x: 0, y: 0 });
  };
  const step = (offset: number) => {
    reset();
    setPosition((n) => Math.max(0, Math.min(n + offset, images.length - 1)));
  };
  const scale = (delta: number) => {
    if (zoom + delta <= 1) reset();
    else {
      const next = Math.min(6, zoom + delta);
      if (next < zoom) setPan((p) => ({ x: (p.x * (next - 1)) / (zoom - 1), y: (p.y * (next - 1)) / (zoom - 1) }));
      setZoom(next);
    }
  };
  useLayoutEffect(() => {
    const node = dialog.current!;
    const opener = document.activeElement;
    node.showModal();
    return () => {
      node.close();
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus({ preventScroll: true });
    };
  }, []);
  return (
    <dialog
      ref={dialog}
      aria-label={t("inspector.preview")}
      className="zc-dialog zc-viewer"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (e.target === dialog.current) onClose();
      }}
      onKeyDown={(e) => {
        if (e.ctrlKey || e.altKey || e.metaKey) return;
        if (e.key === "ArrowLeft") step(-1);
        else if (e.key === "ArrowRight") step(1);
        else if (e.key === "+" || e.key === "=") scale(0.5);
        else if (e.key === "-") scale(-0.5);
        else if (e.key === "0") reset();
        else return;
        e.preventDefault();
      }}
    >
      <div className="flex h-full flex-col">
        <header className="flex h-12 shrink-0 items-center gap-3 px-4">
          <span className="min-w-0 flex-1 truncate text-[13px] font-medium" aria-live="polite" dir="auto">
            {image.name}
          </span>
          <span className="text-[12px] tabular-nums text-text-secondary">
            {position + 1} / {images.length}
          </span>
          <button className="zc-icon-btn" onClick={onClose} aria-label={t("window.close")}>
            <X size={17} />
          </button>
        </header>
        <div
          className="relative grid min-h-0 flex-1 touch-none place-items-center overflow-hidden bg-subtle"
          onWheel={(e) => scale(e.deltaY < 0 ? 0.5 : -0.5)}
          onDoubleClick={() => (zoom > 1 ? reset() : scale(1))}
          onPointerDown={(e) => {
            if (zoom === 1 || e.button !== 0) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            drag.current = { x: e.clientX - pan.x, y: e.clientY - pan.y, id: e.pointerId };
          }}
          onPointerMove={(e) => {
            const origin = drag.current;
            if (!origin || origin.id !== e.pointerId) return;
            const clamp = (v: number, d: number) => Math.max(-d, Math.min(d, v));
            setPan({
              x: clamp(e.clientX - origin.x, (e.currentTarget.clientWidth * (zoom - 1)) / 2),
              y: clamp(e.clientY - origin.y, (e.currentTarget.clientHeight * (zoom - 1)) / 2),
            });
          }}
          onLostPointerCapture={() => {
            drag.current = null;
          }}
        >
          {large || small ? (
            <img
              key={image.path}
              src={large || small || undefined}
              alt={image.name}
              draggable={false}
              className="absolute h-full w-full select-none object-contain"
              style={{
                transform: `translate(${pan.x}px,${pan.y}px) scale(${zoom})`,
                cursor: zoom > 1 ? "grab" : "zoom-in",
              }}
            />
          ) : (
            <span role="status">{large === null ? t("status.cantBeRead") : t("common.checking")}</span>
          )}
        </div>
        <footer className="flex h-14 shrink-0 items-center justify-center gap-3">
          <button
            className="zc-icon-btn"
            onClick={() => step(-1)}
            disabled={!position}
            aria-label={t("studio.prev")}
          >
            <ChevronLeft size={18} />
          </button>
          <button
            className="zc-icon-btn"
            onClick={() => scale(-0.5)}
            disabled={zoom === 1}
            aria-label={t("studio.zoomOut")}
          >
            <ZoomOut size={16} />
          </button>
          <button
            className="zc-btn zc-btn-ghost text-[12px] tabular-nums"
            onClick={reset}
            aria-label={t("studio.fit")}
          >
            <Maximize size={13} />
            {zoom}×
          </button>
          <button
            className="zc-icon-btn"
            onClick={() => scale(0.5)}
            disabled={zoom === 6}
            aria-label={t("studio.zoomIn")}
          >
            <ZoomIn size={16} />
          </button>
          <button
            className="zc-icon-btn"
            onClick={() => step(1)}
            disabled={position === images.length - 1}
            aria-label={t("studio.next")}
          >
            <ChevronRight size={18} />
          </button>
        </footer>
      </div>
    </dialog>
  );
}
