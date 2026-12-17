import { availableOutputFormats } from "./formatCatalog.mjs";
import { optionSpecsFor, requestOptions } from "./outputOptions.mjs";

// Selection and overrides belong to pending IDs, never filenames or row indexes.
export function planTargets(caps, files, format, families, mixed) {
  const rows = new Map(),
    routes = new Map(),
    groups = new Map();
  let custom = 0;
  for (const file of files) {
    if (file.status !== "Ready" || file.kind === "unknown") continue;
    const key = file.kind + ":" + file.extension;
    if (!routes.has(key)) routes.set(key, availableOutputFormats(caps, file.kind, [file.extension]));
    const allowed = routes.get(key);
    const base = mixed ? (families[file.kind] ?? "") : format;
    const target = file.targetOverride || base;
    if (file.targetOverride) custom++;
    rows.set(file.id, { base, target, allowed, valid: allowed.includes(target) });
    groups.set(file.kind + ":" + target, { family: file.kind, target });
  }
  return { rows, groups: [...groups.values()], custom };
}

export function commonTargets(rows, ids) {
  let intersection;
  for (const id of ids) {
    const choices = rows.get(id)?.allowed;
    if (!choices) return [];
    intersection = intersection ? intersection.filter((f) => choices.includes(f)) : choices;
    if (!intersection.length) break;
  }
  return intersection ?? [];
}

export function assignTarget(files, rows, ids, target) {
  if (target && !commonTargets(rows, ids).includes(target)) return files;
  return files.map((file) =>
    ids.has(file.id) && rows.has(file.id) ? { ...file, targetOverride: target || undefined } : file,
  );
}

// Icon sizing is scoped to ICO. A shared image resize must never shrink the
// photos in the same batch just because another file is becoming an icon.
export const iconSizes = [32, 64, 128, 256];
export function conversionOptions(caps, family, target, values, iconSize = 256) {
  const specs = optionSpecsFor(caps, family, target);
  const result = requestOptions(specs, values, family, target);
  if (
    family === "image" &&
    target === "ico" &&
    specs.some((s) => s.key === "resize_mode" && s.values?.includes("fit_box"))
  ) {
    const side = iconSizes.includes(iconSize) ? iconSize : 256;
    return { ...result, resize_mode: "fit_box", resize_width: side, resize_height: side };
  }
  return result;
}
