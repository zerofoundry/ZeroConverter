import type { IconKind } from "../common/FileTypeIcon";

export type PanelIntent = "preview" | "open" | "reveal" | "chooseFolder" | "resetFolder";
type Fact = { label: string; value: string; tone?: string };
type Content =
  | { id: "preview"; name: string; url?: string | null; label: string; kind: IconKind; loading: boolean }
  | { id: "facts"; title: string; rows: Fact[]; message?: string; detail?: string; danger?: boolean }
  | { id: "result"; path: string; open?: string; reveal: string; error?: string | null }
  | { id: "icons"; url: string; crop: boolean; sizes: number[]; title: string }
  | { id: "message"; title: string; hint?: string }
  | { id: "folder"; title: string; path: string; full: string; change: string; reset?: string; disabled: boolean };
export type PanelModule = Content & { instanceId: string; slot: "body" | "footer"; order: number };
export type Facts = Extract<Content, { id: "facts" }>;

interface Input {
  identity: string;
  preview?: Extract<Content, { id: "preview" }>;
  source?: Facts;
  settings?: Facts;
  outcome?: Facts;
  actions?: Extract<Content, { id: "result" }>;
  warning?: Facts;
  icons?: Extract<Content, { id: "icons" }>;
  empty?: Extract<Content, { id: "message" }>;
  folder?: Extract<Content, { id: "folder" }>;
}
export function panelModel(input: Input): PanelModule[] {
  const modules: PanelModule[] = [];
  function add(content: Content | undefined, key: string, order: number, slot: PanelModule["slot"] = "body") {
    if (content)
      modules.push({ ...content, instanceId: content.id + ":" + key + ":" + input.identity, slot, order });
  }
  add(input.preview, "media", 10);
  add(input.warning, "problem", 15);
  add(input.source, "source", 20);
  add(input.outcome, "output", 30);
  add(input.actions, "actions", 40);
  add(input.icons, "icons", 45);
  add(input.settings, "options", 50);
  add(input.empty, "empty", 60);
  add(input.folder, "destination", 70, "footer");
  return modules;
}
