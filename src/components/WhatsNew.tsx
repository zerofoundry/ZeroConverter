import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowUpRight, Clipboard, FileText, Mouse, Play, X } from "lucide-react";
import { NEWS_VERSION, openCommunity, communityUrl, openTrailer, trailerUrl } from "../application/useWhatsNew";

import discord from "../assets/discord.svg";

export function WhatsNew({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  const ref = useRef<HTMLDialogElement>(null);
  const [playing, setPlaying] = useState(false);
  const [failed, setFailed] = useState("");
  useEffect(() => {
    const dialog = ref.current;
    if (dialog && !dialog.open) {
      dialog.showModal();
      dialog.focus();
    }
  }, []);

  return (
    <dialog ref={ref} onClose={(event) => { event.stopPropagation(); onClose(); }} aria-labelledby="news-title"
      className="zc-dialog m-auto outline-none max-h-[94vh] w-[min(576px,94vw)] overflow-y-auto rounded-panel border border-border-subtle bg-surface-1 p-0 text-text-primary">
      <header className="flex items-center gap-3 py-3.5 ps-6 pe-4">
        <h2 id="news-title" className="text-[18px] font-semibold tracking-tight">{t("news.title")}</h2>
        <span className="rounded border border-border-subtle bg-surface-3 px-1.5 py-0.5 font-mono text-[11px] text-text-secondary">{NEWS_VERSION}</span>
        <button type="button" aria-label={t("window.close")} onClick={() => ref.current?.close()}
          className="ms-auto grid size-7 shrink-0 place-items-center rounded-control text-text-secondary hover:bg-surface-3 hover:text-text-primary">
          <X size={18} />
        </button>
      </header>
      <div className="px-6">
        {playing ? (
          <video className="w-full rounded-card bg-black" controls autoPlay muted playsInline
            aria-label={t("news.trailer")} src="/whats-new-030.mp4" />
        ) : (
          <button type="button" onClick={() => setPlaying(true)} dir="ltr"
            className="group relative flex h-[166px] w-full items-center justify-end overflow-hidden rounded-card pe-[6%]">
            <img alt="" src="/whats-new-030.jpg" className="absolute inset-0 size-full object-cover" />
            <span dir="auto" className="relative flex items-center gap-2 rounded-control bg-black/85 px-4 py-2.5 text-[13px] font-semibold text-white group-hover:bg-black">
              <Play size={14} fill="currentColor" />{t("news.trailer")}
            </span>
          </button>
        )}
        <button type="button" onClick={() => openTrailer().catch(() => setFailed(trailerUrl))}
          className="ms-auto mt-2 flex items-center gap-1.5 text-[12px] font-medium text-text-secondary hover:text-text-primary hover:underline">
          {t("news.youtube")}<ArrowUpRight size={13} />
        </button>
        <ul className="pb-2.5">
          {([[Mouse, "wheel"], [FileText, "pdf"], [Clipboard, "clipboard"]] as const).map(([Icon, id]) => (
            <li key={id} className="flex items-center gap-4 py-2.5 ps-1">
              <Icon size={20} strokeWidth={1.8} className="shrink-0 text-accent-strong" />
              <div>
                <h3 className="text-[13px] font-semibold">{t(`news.${id}`)}</h3>
                <p className="mt-0.5 text-[12px] leading-relaxed text-text-secondary">{t(`news.${id}Body`).split(/(Alt \+ V)/).map((part, i) =>
                  part === "Alt + V" ? <kbd key={i} dir="ltr" className="whitespace-nowrap rounded border border-border-subtle bg-surface-3 px-1 font-mono text-[11px]">{part}</kbd> : part
                )}</p>
              </div>
            </li>
          ))}
        </ul>
      </div>
      <footer className="flex flex-wrap items-center justify-between gap-3 border-t border-border-subtle bg-workspace px-6 py-4">
        <button type="button" onClick={() => openCommunity().catch(() => setFailed(communityUrl))}
          className="flex items-center gap-2 text-[12px] font-medium text-text-secondary hover:text-text-primary hover:underline">
          <img src={discord} alt="" width={19} height={19} />{t("news.discord")}<ArrowUpRight size={13} />
        </button>
        <button type="button" className="zc-btn zc-btn-primary" onClick={() => ref.current?.close()}>{t("news.start")}</button>
        {failed && <p role="alert" className="select-text text-[12px] text-text-secondary">{failed}</p>}
      </footer>
    </dialog>
  );
}
