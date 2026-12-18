/** Page numbers named by a range such as "1, 3-5", within 1..total. */
export function pageSet(text, total) {
  const pages = new Set();
  for (const part of text.split(",")) {
    const m = part.trim().match(/^(\d+)(?:\s*-\s*(\d+))?$/);
    if (!m) continue;
    const from = +m[1], to = m[2] ? +m[2] : from;
    for (let n = Math.max(1, Math.min(from, to)); n <= Math.min(total, Math.max(from, to)); n++) pages.add(n);
  }
  return pages;
}

/** The shortest range text for these pages, in ascending order: "1, 3-5". */
export function rangeText(pages) {
  const sorted = [...pages].sort((a, b) => a - b);
  const parts = [];
  for (let i = 0; i < sorted.length; i++) {
    let j = i;
    while (j + 1 < sorted.length && sorted[j + 1] === sorted[j] + 1) j++;
    parts.push(j > i ? `${sorted[i]}-${sorted[j]}` : String(sorted[i]));
    i = j;
  }
  return parts.join(", ");
}
