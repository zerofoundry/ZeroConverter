const rad = Math.PI / 180;
const clamp = (x, lo, hi) => Math.max(lo, Math.min(hi, x));
const angle = (dx, dy) => Math.atan2(dx, -dy) / rad;

// Compare against the start of this rest, not the previous pointer event.
// Otherwise slow travel can look like a series of stationary samples.
export function sameRest(start, index, point) {
  return !!start && start.index === index &&
    Math.hypot(point.x - start.origin.x, point.y - start.origin.y) <= 5;
}

// CSS pixels throughout, including fractional display scales. Keep space for the hint.
// `scale`: the size chosen in Settings, 1 for the usual wheel.
export function mainDial({ width, height }, anchor, scale = 1) {
  const size = Math.max(1, Math.min(314 * scale, width - 16, height - 56));
  const margin = size / 2 + 8;
  return {
    x: clamp(anchor?.x ?? width / 2, margin, width - margin),
    y: clamp(anchor?.y ?? height / 2, margin, height - margin - 40),
    size, back: null, cards: null,
  };
}

// Keep the pointer at the origin, even where the circle would be clipped.
// In that case fan inward. Give the card pointing toward the parent to Back.
export function childDial({ width, height }, parent, origin, count, axis, scale = 1) {
  const { x, y } = origin;
  const back = angle(parent.x - x, parent.y - y);
  // The origin follows the pointer. Labels follow the learned parent axis.
  // The actual approach vector is still available for retracing the gesture.
  const dial = { x, y, size: 268 * scale, back: axis ?? back, incoming: back, cards: null };
  if (Math.min(x, y, width - x, height - y) >= dial.size / 2) return dial;

  const side = x < width / 2 ? 1 : -1;
  const pitch = Math.min(55, (height - 16) / count);
  const first = clamp(y - pitch * (count - 1) / 2, 8 + pitch / 2, height - 8 - pitch * (count - .5));
  const reach = Math.min(44, (side > 0 ? width - x : x) - 116);
  const cards = Array.from({ length: count }, (_, index) => ({
    x: x + side * (77 + Math.sin(Math.PI * index / (count - 1)) * reach),
    y: first + index * pitch, height: pitch - 5,
  }));
  const score = p => Math.cos((angle(p.x - x, p.y - y) - back) * rad);
  const best = cards.reduce((a, b) => score(a) > score(b) ? a : b);
  return { ...dial, cards: [...cards.filter(p => p !== best), best] };
}

function polar(a, radius) {
  return { x: 50 + radius * Math.sin(a * rad), y: 50 - radius * Math.cos(a * rad) };
}

export function sector(dial, index, count) {
  const step = 360 / count;
  const a = dial.back === null ? index * step : dial.back + (index + 1) * step;
  const arc = (r, gap, sign) => Array.from({ length: 49 }, (_, k) => {
    const p = polar(a + sign * (step / 2 - gap) * (k - 24) / 24, r);
    return p.x + "% " + p.y + "%";
  });
  const points = [...arc(47.4, .55, 1), ...arc(21.7, 1.1, -1)];
  return { angle: a, label: polar(a, 33.5), tip: polar(a, 44.3), clip: "polygon(" + points.join(",") + ")" };
}

// The path to another card can cross Back or its usual 31-degree cone.
// Limit automatic reversal to the clear gap between those directions.
export function reversing(dial, count, point) {
  if (dial.back === null || Math.hypot(point.x - dial.x, point.y - dial.y) < (dial.cards ? 32 : dial.size * .21)) return false;
  const distance = p => Math.abs(((angle(p.x - dial.x, p.y - dial.y) - (dial.incoming ?? dial.back) + 900) % 360) - 180);
  const gap = dial.cards ? Math.min(...dial.cards.slice(0, -1).map(distance)) / 2 : 31;
  return distance(point) < Math.min(31, 180 / count, gap);
}

// Releasing on a painted button takes precedence over directional gestures.
export function locate(dial, count, point, dragging = false) {
  if (!count) return -1;
  const x = point.x - dial.x, y = point.y - dial.y;
  const distance = Math.hypot(x, y);
  const child = dial.back !== null;
  const delta = ((angle(x, y) - (dial.back ?? 0) + 540) % 360) - 180;
  const card = dial.cards?.findIndex(p =>
    Math.abs(p.x - point.x) <= 38 && Math.abs(p.y - point.y) <= p.height / 2);
  if (card >= 0) return card;
  if (reversing(dial, count, point)) return count - 1;
  // A small overshoot is natural during a flick. Only extend a held gesture.
  if (dial.cards || distance < dial.size * .21 || distance > dial.size * .49 + (dragging ? 30 : 0)) return -1;
  return (Math.round(delta * count / 360) + count - (child ? 1 : 0)) % count;
}

export function nextEnabled(items, current, direction) {
  let index = current < 0 && direction < 0 ? 0 : current;
  for (let i = 0; i < items.length; i++) {
    index = (index + direction + items.length) % items.length;
    if (!items[index].disabled) return index;
  }
  return -1;
}

// Release at a new origin, or immediately after reversing, must never
// run the default action underneath it. Only fresh movement can re-arm.
export function release(gesture, index, items, child) {
  if (gesture.blocked || index < 0 || index !== gesture.index) return "none";
  if (child && index === items.length - 1) return "back";
  const item = items[index];
  if (!item || item.disabled || item.id !== gesture.id) return "none";
  if (item.openOnClick) return item.children?.length ? "open" : "none";
  return "choose";
}
