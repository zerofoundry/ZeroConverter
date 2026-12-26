import { availableOutputFormats } from "./formatCatalog.mjs";
import { conversionOptions } from "./batchTargets.mjs";
import { isAllowed, missingRequiredSpecs, optionSpecsFor, withValue } from "./outputOptions.mjs";
import { targetNeedsFfmpeg } from "./submission.mjs";

// Presentation preference only. The registry still owns every supported route.
export const defaultSlots = ["jpg", "webp", "avif", "pdf", "png"];
// -1 opens submenus only on hold or right-click. 0 and 50 are for the impatient.
export const delays = [0, 50, 150, 200, 300, 450, -1];
/** Wheel sizes in percent of the usual one. The window fits the largest with its submenus. */
export const sizes = [85, 100, 115, 130];
export const defaultWheel = { v: 2, delay: 200, slots: defaultSlots, hints: true, animation: true, size: 100 };
// Directions for sound and video, fixed for now: the settings page arranges pictures.
export const familySlots = { audio: ["mp3", "wav", "flac", "ogg", "opus"], video: ["mp4", "webm", "mkv", "gif", "mp3"] };
export const wheelKey = "zc-wheel-preferences-v1";

export function preferences(input = {}) {
  const slots = input?.slots;
  return {
    // Before v2, 0 meant "hold or right-click".
    delay: input?.v !== 2 && input?.delay === 0 ? -1 : delays.includes(input?.delay) ? input.delay : 200,
    v: 2,
    slots: Array.isArray(slots) && slots.length === 5 && new Set(slots).size === 5 &&
      slots.every(s => typeof s === "string" && /^[a-z0-9]{1,12}$/.test(s)) ? slots : defaultSlots,
    hints: input?.hints !== false, animation: input?.animation !== false,
    size: sizes.includes(input?.size) ? input.size : 100,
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

export function wheelFormats(caps, family = "image") {
  return caps?.families.find(f => f.family === family)?.descriptors
    .filter(d => d.can_write && (family !== "image" || !d.needs_ffmpeg)).map(d => d.id) ?? [];
}

const label = id => id === "webp" ? "WebP" : id.toUpperCase();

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
  if (files[0].kind === "audio") return types.every(s => s === "mp3") ? "" : "mp3";
  if (files[0].kind === "video") return types.every(s => s === "mp4") ? "" : "mp4";
  if (types.every(s => ["heic","heif","hif","avif","jxl"].includes(s))) return "jpg";
  if (types.every(s => ["svg","dds","ktx2","psd","ico","webp","tga"].includes(s))) return "png";
  if (types.every(s => ["png","jpg","jpeg","bmp"].includes(s))) return "webp";
  return "";
}
export function quickTargets(caps, files, clipboard, more, lossless, prefs = defaultWheel, text = {}) {
  const { slots: pictureSlots, hints } = preferences(prefs);
  const actions = new Map();
  const empty = { items: [], actions };
  // One kind per wheel. A mixed selection has no common target.
  const family = files[0]?.kind;
  if (!files.length || !["image", "audio", "video"].includes(family) || (clipboard && family !== "image") ||
    files.some(f => f.kind !== family || f.probe_status === "Failed")) return empty;
  const suggested = hints ? suggestion(files,clipboard) : "";
  const slots = family === "image" ? pictureSlots : familySlots[family];
  const formats = availableOutputFormats(caps, family, files.map(f => f.extension));
  const choices = new Map();
  for (const target of formats) {
    if (clipboard && !["png", "webp", "jpg"].includes(target)) continue;
    // Pictures to video stay in the main window.
    const ffmpeg = targetNeedsFfmpeg(caps, family, target);
    if (family === "image" && ffmpeg) continue;
    const specs = optionSpecsFor(caps, family, target);
    if (missingRequiredSpecs([{ family, target, specs }], {}).length) continue;
    const name = label(target);
    const item = { id: target, label: name, hint: files.length > 1 ? files.length + " × " + name : name };
    if (target === suggested) item.suggested = true;
    if (hints && text[target]) item.hint += " · " + text[target];
    const register = (id, values) => actions.set(id, { target, ffmpeg, options: conversionOptions(caps, family, target, values) });
    register(target, {});
    if (target === "pdf" && !clipboard && files.length > 1 && text.combine) {
      item.defaultLabel = files.length + " × PDF";
      item.children = [
        { id: "pdf-one", label: "1 PDF", hint: text.combine },
        { id: "pdf", label: item.defaultLabel, hint: text.pdf },
      ];
    }
    const bitrate = specs.find(s => s.key === "bitrate_kbps" && s.quick && s.presets?.length);
    if (bitrate) {
      const def = bitrate.default ? bitrate.default + " kbps" : "";
      item.defaultLabel = [text.standard, def].filter(Boolean).join(" · ");
      const children = [];
      for (const kbps of [...bitrate.presets].sort((a, b) => b - a).slice(0, 4)) {
        if (!isAllowed(bitrate, kbps)) continue;
        const id = target + "-" + kbps;
        register(id, withValue({}, bitrate, family, target, kbps));
        children.push({ id, label: String(kbps), detail: "kbps", hint: name + " · " + kbps + " kbps" });
      }
      if (children.length) item.children = children;
    }
    const quality = specs.find(s => s.key === "quality" && s.quick);
    const mode = specs.find(s => s.key === "webp_mode");
    if (quality && family === "image") {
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
        children.push({ id, label: q + "%", detail, hint: name + " · " + q + "%" });
      }
      if (children.length) item.children = children;
    }
    choices.set(target, item);
  }
  if (!choices.size) return empty;
  const entry = id => choices.get(id) ?? { id, label: label(id), disabled: true };
  const items = slots.map(entry);
  const others = wheelFormats(caps, family).filter(id => !slots.includes(id)).map(entry);
  const children = overflow(others, more);
  items.push({ id: "more", label: more, children, disabled: !others.some(i => !i.disabled), openOnClick: true,
    suggested: others.some(i => i.suggested), hint: others.filter(i => !i.disabled).map(i => i.label).join(" · ") });
  return { items, actions };
}
