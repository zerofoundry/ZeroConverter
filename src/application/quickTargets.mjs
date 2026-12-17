import { availableOutputFormats } from "./formatCatalog.mjs";
import { conversionOptions } from "./batchTargets.mjs";
import { isAllowed, missingRequiredSpecs, optionSpecsFor, withValue } from "./outputOptions.mjs";
import { targetNeedsFfmpeg } from "./submission.mjs";

// Presentation preference only. The registry still owns every supported route.
export const defaultSlots = ["jpg", "webp", "avif", "pdf", "png"];
export const defaultWheel = { delay: 200, slots: defaultSlots, hints: true, animation: true };
export const wheelKey = "zc-wheel-preferences-v1";

export function preferences(input = {}) {
  const slots = input?.slots;
  return {
    delay: [0, 150, 200, 300, 450].includes(input?.delay) ? input.delay : 200,
    slots: Array.isArray(slots) && slots.length === 5 && new Set(slots).size === 5 &&
      slots.every(s => typeof s === "string" && /^[a-z0-9]{1,12}$/.test(s)) ? slots : defaultSlots,
    hints: input?.hints !== false, animation: input?.animation !== false,
  };
}

export function loadPreferences() {
  try {
    const saved = localStorage.getItem(wheelKey);
    if (saved) return preferences(JSON.parse(saved));
    const old = localStorage.getItem("zc-wheel-hover-ms");
    if (old !== null) return preferences({delay:Number(old)});
  } catch { /* Safe defaults if storage is unavailable. */ }
  return preferences();
}

export function assignSlot(slots, index, target) {
  const next = slots.slice();
  const previous = slots.indexOf(target);
  if (previous !== -1) next[previous] = slots[index];
  next[index] = target;
  return next;
}

export function wheelFormats(caps) {
  return caps?.families.find(f => f.family === "image")?.descriptors
    .filter(d => d.can_write && !d.needs_ffmpeg).map(d => d.id) ?? [];
}

// Groups reserve a return direction. Never let overflow become a list over the way back.
function overflow(items, label, page = 1) {
  if (items.length <= 6) return items;
  const rest = items.slice(5);
  return [...items.slice(0, 5), { id: "page-" + page, label: label + " " + (page + 1),
    openOnClick: true, disabled: rest.every(item=>item.disabled), children: overflow(rest, label, page + 1) }];
}

function suggestion(files, clipboard) {
  if (clipboard) return "png";
  const types = files.map(f => f.extension.toLowerCase());
  if (types.every(s => ["heic","heif","hif","avif","jxl"].includes(s))) return "jpg";
  if (types.every(s => ["svg","dds","ktx2","psd","ico","webp","tga"].includes(s))) return "png";
  if (types.every(s => ["png","jpg","jpeg","bmp"].includes(s))) return "webp";
  return "";
}
export function quickTargets(caps, files, clipboard, more, lossless, prefs = defaultWheel, text = {}) {
  const { slots, hints } = preferences(prefs);
  const suggested = hints ? suggestion(files,clipboard) : "";
  const actions = new Map();
  const empty = { items: [], actions };
  if (!files.length || files.some(f => f.kind !== "image" || f.probe_status === "Failed")) return empty;
  const formats = availableOutputFormats(caps, "image", files.map(f => f.extension));
  const choices = new Map();
  for (const target of formats) {
    if (clipboard && !["png", "webp", "jpg"].includes(target)) continue;
    if (targetNeedsFfmpeg(caps, "image", target)) continue;
    const specs = optionSpecsFor(caps, "image", target);
    if (missingRequiredSpecs([{ family: "image", target, specs }], {}).length) continue;
    const label = target === "webp" ? "WebP" : target.toUpperCase();
    const item = { id: target, label, hint: files.length > 1 ? files.length + " × " + label : label };
    if (target === suggested) item.suggested = true;
    if (hints && text[target]) item.hint += " · " + text[target];
    const register = (id, values) => actions.set(id, { target, options: conversionOptions(caps, "image", target, values) });
    register(target, {});
    if (target === "pdf" && !clipboard && files.length > 1 && text.combine) {
      item.defaultLabel = files.length + " × PDF";
      item.children = [
        { id: "pdf-one", label: "1 PDF", hint: text.combine },
        { id: "pdf", label: item.defaultLabel, hint: text.pdf },
      ];
    }
    const quality = specs.find(s => s.key === "quality" && s.quick);
    const mode = specs.find(s => s.key === "webp_mode");
    if (quality) {
      const def = mode?.default === "lossless" ? lossless : quality.default + "%";
      item.defaultLabel = [text.standard, def].filter(Boolean).join(" · ");
      const children = [];
      if (mode && isAllowed(mode, "lossless")) {
        const id = target + "-lossless";
        register(id, withValue({}, mode, "image", target, "lossless"));
        children.push({ id, label: lossless });
      }
      for (const q of mode ? [90,80,60] : [95,85,70,50]) {
        if (!isAllowed(quality, q)) continue;
        const values = withValue({}, quality, "image", target, q);
        const id = target + "-" + q;
        register(id, mode ? withValue(values, mode, "image", target, "lossy") : values);
        const detail = q >= 90 ? text.high : q >= 75 ? text.balanced : text.small;
        children.push({ id, label: q + "%", detail, hint: label + " · " + q + "%" });
      }
      if (children.length) item.children = children;
    }
    choices.set(target, item);
  }
  if (!choices.size) return empty;
  const entry = id => choices.get(id) ?? { id, label: id === "webp" ? "WebP" : id.toUpperCase(), disabled: true };
  const items = slots.map(entry);
  const others = wheelFormats(caps).filter(id => !slots.includes(id)).map(entry);
  const children = overflow(others, more);
  items.push({ id: "more", label: more, children, disabled: !others.some(i => !i.disabled), openOnClick: true,
    suggested: others.some(i => i.suggested), hint: others.filter(i => !i.disabled).map(i => i.label).join(" · ") });
  return { items, actions };
}
