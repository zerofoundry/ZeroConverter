import type { OptionSpecDto } from "../../application/converterTypes";
import type { OptionValues } from "../../application/outputOptions.mjs";
import { valueOf } from "../../application/outputOptions.mjs";
import { iconSizes } from "../../application/batchTargets.mjs";

export interface OptionSection {
  family: string;
  target: string;
  specs: OptionSpecDto[];
}
export type RailIntent = { type: "size"; size: number } | { type: "crop"; spec: OptionSpecDto; crop: boolean };
type Section = OptionSection & { instanceId: string; order: number; shared: boolean };
export type RailModule = Section &
  (
    | { id: "fields" }
    | { id: "icon"; size: number; sizes: number[]; crop: boolean; spec: OptionSpecDto; preview?: string | null }
  );

export function railModel(
  sections: OptionSection[],
  values: OptionValues,
  size: number,
  preview?: string | null,
): RailModule[] {
  const seen = new Set<string>();
  const items: RailModule[] = [];
  for (const s of sections) {
    const crop = s.specs.find((x) => x.key === "ico_crop");
    const key = s.family + ":" + s.target;
    if (crop && s.target === "ico") {
      items.push({
        ...s,
        id: "icon",
        instanceId: "icon:" + key,
        order: items.length,
        shared: false,
        preview,
        size,
        sizes: iconSizes,
        crop: valueOf(crop, values, s.family, s.target) === true,
        spec: crop,
      });
      continue;
    }
    const shared = sections.some((x) => x !== s && x.family === s.family && x.target !== "ico");
    if (shared && !seen.has(s.family)) {
      const specs = s.specs.filter((x) => x.scope === "family");
      if (specs.length)
        items.push({
          ...s,
          id: "fields",
          instanceId: "common:" + s.family,
          order: items.length,
          shared: true,
          specs,
        });
      seen.add(s.family);
    }
    const specs = shared ? s.specs.filter((x) => x.scope !== "family") : s.specs;
    if (specs.length)
      items.push({ ...s, id: "fields", instanceId: "fields:" + key, order: items.length, shared: false, specs });
  }
  return items;
}
