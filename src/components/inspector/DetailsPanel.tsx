import { ExternalLink, FolderOpen, Maximize2 } from "lucide-react";
import { FileTypeIcon } from "../common/FileTypeIcon";
import type { PanelIntent, PanelModule } from "./panelModel";

type Props = { modules: PanelModule[]; onIntent: (intent: PanelIntent) => void };
type Views = {
  [K in PanelModule["id"]]: (m: Extract<PanelModule, { id: K }>, send: Props["onIntent"]) => React.ReactNode;
};

const views: Views = {
  preview: (m, send) => (
    <div className="px-4 pb-4">
      {m.url ? (
        <button type="button" className="zc-enlarge" aria-label={m.label} onClick={() => send("preview")}>
          <img src={m.url} alt={m.name} className="h-full w-full object-contain" />
          <Maximize2 size={17} aria-hidden="true" />
        </button>
      ) : m.loading ? (
        <div className="aspect-[16/10] animate-pulse rounded-card bg-subtle" />
      ) : (
        <FileTypeIcon kind={m.kind} className="mb-3 h-9 w-9 opacity-50" />
      )}
      <p className="mt-2 break-all text-[13px] font-medium" dir="auto">
        {m.name}
      </p>
    </div>
  ),
  facts: (m) => (
    <section className="space-y-1.5 border-t border-separator px-4 py-3.5">
      <h3 className={"zc-label mb-2 " + (m.danger ? "!text-danger" : "")}>{m.title}</h3>
      {m.rows.map((row, i) => (
        <div key={i} className="zc-meta">
          <span>{row.label}</span>
          <span className={row.tone}>{row.value}</span>
        </div>
      ))}
      {m.message && <p className="text-[12px] text-text-secondary">{m.message}</p>}
      {m.detail && (
        <p className="select-text whitespace-pre-wrap break-words rounded-control bg-subtle p-2.5 font-mono text-[11px] text-text-secondary">
          {m.detail}
        </p>
      )}
    </section>
  ),
  result: (m, send) => (
    <div className="space-y-2 px-4 pb-4">
      <p className="select-text break-all font-mono text-[11px] text-text-tertiary">{m.path}</p>
      <div className="flex flex-wrap gap-2">
        {m.open && (
          <button className="zc-btn zc-btn-secondary flex-1" onClick={() => send("open")}>
            <ExternalLink size={13} />
            {m.open}
          </button>
        )}
        <button className="zc-btn zc-btn-secondary flex-1" onClick={() => send("reveal")}>
          <FolderOpen size={13} />
          {m.reveal}
        </button>
      </div>
      {m.error && (
        <p role="alert" className="text-[12px] text-danger">
          {m.error}
        </p>
      )}
    </div>
  ),
  icons: (m) => (
    <section className="border-t border-separator p-4">
      <h3 className="zc-label">{m.title}</h3>
      <div className="mt-4 flex items-end justify-between">
        {m.sizes.map((n) => (
          <div key={n} className="grid justify-items-center gap-1 text-[11px] text-text-tertiary">
            <img src={m.url} alt="" style={{ width: n, height: n, objectFit: m.crop ? "cover" : "contain" }} />
            {n}
          </div>
        ))}
      </div>
    </section>
  ),
  message: (m) => (
    <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center text-[13px] text-text-secondary">
      {m.title}
      {m.hint && <span className="text-[12px] text-text-tertiary">{m.hint}</span>}
    </div>
  ),
  folder: (m, send) => (
    <div className="shrink-0 space-y-2 border-t border-separator p-4">
      <h3 className="zc-label">{m.title}</h3>
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 truncate text-[12px] text-text-secondary" title={m.full}>
          {m.path}
        </span>
        {m.reset && (
          <button
            onClick={() => send("resetFolder")}
            disabled={m.disabled}
            className="zc-btn zc-btn-sm zc-btn-ghost"
          >
            {m.reset}
          </button>
        )}
        <button
          onClick={() => send("chooseFolder")}
          disabled={m.disabled}
          className="zc-btn zc-btn-sm zc-btn-secondary"
        >
          {m.change}
        </button>
      </div>
    </div>
  ),
};

function ModuleHost({ modules, slot, onIntent }: Props & { slot: PanelModule["slot"] }) {
  return modules
    .filter((m) => m.slot === slot)
    .sort((a, b) => a.order - b.order)
    .map((m) => {
      // Each renderer consumes only its matching discriminant.
      const draw = views[m.id] as (item: PanelModule, send: Props["onIntent"]) => React.ReactNode;
      return (
        <div className="contents" key={m.instanceId}>
          {draw(m, onIntent)}
        </div>
      );
    });
}

export function DetailsPanel({ title, ...props }: Props & { title: string }) {
  return (
    <aside className="shell-inspector flex h-full select-none flex-col overflow-hidden" aria-label={title}>
      <div className="flex h-11 shrink-0 items-center px-4">
        <h2 className="type-panel-header text-text-primary">{title}</h2>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto" key={props.modules[0]?.instanceId}>
        <ModuleHost slot="body" {...props} />
      </div>
      <ModuleHost slot="footer" {...props} />
    </aside>
  );
}
