import { useLayoutEffect, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent, PointerEvent, ReactNode } from "react";
import { ArrowUp, ChevronUp, Files, File, Image, Layers, Grid3X3, FileText, Box, Ellipsis, Scissors, FileDown, Music, Film } from "lucide-react";
import { childDial, locate, mainDial, nextEnabled, release, reversing, sameRest, sector, type Dial, type Point } from "../../application/wheel.mjs";
import "./wheel.css";

export type WheelItem = {
  id: string;
  label: string;
  detail?: string;
  defaultLabel?: string;
  suggested?: boolean;
  hint?: string;
  icon?: ReactNode;
  disabled?: boolean;
  children?: readonly WheelItem[];
  /** Groups require a child. Other items also allow a quick click on their default. */
  openOnClick?: boolean;
};

export type ConversionWheelProps = {
  title: string;
  subtitle: string;
  thumbnail?: ReactNode;
  stacked?: boolean;
  items: readonly WheelItem[];
  labels: { back: string; options: string; hold: string; cancel: string; targets: string };
  onChoose: (id: string) => void;
  onCancel: () => void;
  anchor?: Point;
  /** Zero keeps the explicit press / right-click interaction. */
  hoverDelay?: number;
  /** 1 for the usual size. */
  scale?: number;
  /** Pointer events from outside the page: a held mouse button let go, or files dragged over or dropped. */
  external?: (handler: (kind: "over" | "drop" | "release", point: Point) => void) => () => void;
  /** The drawn parts, after each change, so the rest of the window can let clicks through. */
  onShape?: (parts: { round: boolean; rect: DOMRect }[]) => void;
  /** How many submenus are open: one opened by a drop waits for a choice. */
  onDepth?: (depth: number) => void;
  animation?: boolean;
};

type Level = { id: string; at: Point; axis?: number };
type Drag = {
  pointer: number; start: Point; last: Point; moved: boolean;
  index: number; id?: string; blocked: boolean; returned?: number;
};
const viewport = () => ({ width: window.innerWidth, height: window.innerHeight });
const client = (e: { clientX: number; clientY: number }) => ({ x: e.clientX, y: e.clientY });
const position = (p: Point) => ({ left: p.x + "%", top: p.y + "%" });
const indexOf = (el: EventTarget | null) => el instanceof Element
  ? Number(el.closest<HTMLElement>("[data-index]")?.dataset.index ?? -1) : -1;
const icons: Record<string, typeof Image> = {
  jpg: Image, webp: Layers, png: Image, avif: Grid3X3, pdf: FileText, dds: Box, ktx2: Box,
  extract: Scissors, compact: FileDown, text: FileText, "pdf-one": Files,
  mp3: Music, wav: Music, flac: Music, ogg: Music, opus: Music, aiff: Music, m4a: Music, aac: Music,
  mp4: Film, mkv: Film, mov: Film, webm: Film, gif: Image,
};

export function ConversionWheel(props: ConversionWheelProps) {
  const { title, subtitle, thumbnail, stacked, labels, items, anchor } = props;
  const [view, setView] = useState(viewport);
  const [levels, setLevels] = useState<Level[]>([]);
  const [hot, setHot] = useState(-1);
  const modal = useRef<HTMLDialogElement>(null);
  const drag = useRef<Drag | null>(null);
  const timer = useRef<number | undefined>(undefined);
  const resting = useRef<{ index: number; origin: Point; last: Point } | null>(null);
  const progress = useRef<Animation | undefined>(undefined);
  const returned = useRef(-1);
  const hoverDelay = props.hoverDelay ?? 200;
  const animate = props.animation !== false && !document.documentElement.hasAttribute("data-reduce-motion") &&
    !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const done = useRef(false);
  const focusAfter = useRef(-1);
  const pointerBack = useRef(false);
  const callbacks = useRef(props);
  useLayoutEffect(() => { callbacks.current = props; });
  const outside = useRef<(kind: "over" | "drop" | "release", point: Point) => void>(() => {});
  useLayoutEffect(() => props.external?.((kind, point) => outside.current(kind, point)), []);

  const scale = props.scale ?? 1;
  const root = mainDial(view, anchor, scale);
  let dial = root;
  let parent: WheelItem | undefined;
  let choices = items;
  let previousFrame = root;
  let previousChoices = items;
  for (const level of levels) {
    previousFrame = dial;
    previousChoices = dial === root ? choices : [...choices, {id:"",label:labels.back}];
    parent = choices.find(item => item.id === level.id && !item.disabled);
    if (!parent?.children?.length) break;
    choices = parent.children;
    dial = childDial(view, dial, level.at, choices.length + 1, level.axis, scale);
  }
  const child = levels.length > 0;
  const menu = child ? [...choices, { id: "", label: labels.back }] : choices;
  const hasDefault = !!parent && !parent.openOnClick;
  const selected = menu[hot];
  const hint = selected?.hint ?? selected?.label ?? (parent ? parent.defaultLabel ?? (title + " / " + parent.label) :
    items.find(item => item.suggested && !item.disabled)?.hint ?? subtitle);

  function stopRest() {
    window.clearTimeout(timer.current);
    resting.current = null;
    progress.current?.cancel();
    progress.current = undefined;
  }

  function abort() {
    stopRest();
    drag.current = null;
  }

  const gone = useRef(false);
  function finish(id?: string) {
    if (done.current) return;
    done.current = true;
    abort();
    const dispatch = () => {
      // A wheel replaced by the next opening has nothing left to close.
      if (gone.current) return;
      if (id === undefined) callbacks.current.onCancel();
      else callbacks.current.onChoose(id);
    };
    const dialog = modal.current;
    if (!dialog || !animate || !document.hasFocus()) { dispatch(); return; }
    dialog.classList.add("cw-closing");
    // A bounded delay also works when WebView2 throttles its animation clock.
    window.setTimeout(dispatch, 105);
  }

  function focus(index: number) {
    const target = modal.current?.querySelector<HTMLButtonElement>('[data-index="' + index + '"]');
    target?.focus({ preventScroll: true });

  }

  useLayoutEffect(() => {
    gone.current = false;
    const element = modal.current!;
    element.showModal();
    const close = () => finish();
    const resize = () => {
      abort();
      setHot(-1);
      setLevels([]);
      setView(viewport());
    };
    window.addEventListener("blur", close);
    window.addEventListener("resize", resize);
    return () => {
      abort();
      gone.current = true;
      window.removeEventListener("blur", close);
      window.removeEventListener("resize", resize);
      element.close();
    };
  }, []);

  // After the dialog above is open: a closed dialog has no size to measure.
  // Dials, the faded parent and the hint, with room for the hover lift and shadow.
  useLayoutEffect(() => {
    const root = modal.current;
    if (!root || !callbacks.current.onShape) return;
    const grow = (r: DOMRect, by: number) => new DOMRect(r.x - by, r.y - by, r.width + 2 * by, r.height + 2 * by);
    const parts: { round: boolean; rect: DOMRect }[] = [];
    root.querySelectorAll<HTMLElement>(".cw-dial").forEach(dial => {
      if (dial.classList.contains("cw-edge"))
        dial.querySelectorAll<HTMLElement>(".cw-slice, .cw-hub").forEach(el => parts.push({ round: false, rect: grow(el.getBoundingClientRect(), 6) }));
      else parts.push({ round: true, rect: grow(dial.getBoundingClientRect(), 10) });
    });
    root.querySelectorAll<HTMLElement>(".cw-hint").forEach(el => parts.push({ round: false, rect: grow(el.getBoundingClientRect(), 4) }));
    callbacks.current.onShape(parts);
  });

  useLayoutEffect(() => {
    focus(focusAfter.current);
    focusAfter.current = -1;
    props.onDepth?.(levels.length);
  }, [levels]);
  useLayoutEffect(() => {
    if (child && !parent?.children?.length) finish();
  }, [child, parent]);

  function enter(index: number, at?: Point) {
    const item = menu[index];
    if (!item?.children?.length || item.disabled || done.current) return;
    const label = modal.current?.querySelector('[data-index="' + index + '"] .cw-label')?.getBoundingClientRect();
    if (!at && !label) return;
    const point = at ?? { x: label!.left + label!.width / 2, y: label!.top + label!.height / 2 };
    if (point.x < 0 || point.y < 0 || point.x > view.width || point.y > view.height) return;
    stopRest();
    returned.current = -1;
    if (drag.current) {
      Object.assign(drag.current, { start: point, moved: false, blocked: true, index: -1, id: undefined });
    }
    pointerBack.current = !!at;
    setHot(-1);
    const axis = dial.cards ? undefined : (sector(dial, index, menu.length).angle % 360) - 180;
    setLevels([...levels, { id: item.id, at: point, axis }]);
  }

  function back(keyboard = false) {
    stopRest();
    const parentItems = levels.slice(0, -1).reduce((options, level) =>
      options.find(item => item.id === level.id)?.children ?? [], items);
    const previous = parentItems.findIndex(item => item.id === parent?.id);
    returned.current = previous;
    if (drag.current) Object.assign(drag.current, { blocked: true, returned: previous, index: -1 });
    pointerBack.current = !keyboard && levels.length > 1;
    focusAfter.current = keyboard ? previous : -1;
    setHot(-1);
    setLevels(levels.slice(0, -1));
  }

  function activate(index: number, at?: Point, g: Pick<Drag, "blocked" | "index" | "id"> = { blocked: false, index, id: menu[index]?.id }) {
    switch (release(g, index, menu, child)) {
      case "back": back(!at); break;
      case "open": enter(index, at); break;
      case "choose": finish(menu[index].id); break;
    }
  }

  function rest(index: number, point: Point, held: boolean) {
    if (done.current || (!held && !hoverDelay) || !menu[index]?.children?.length || menu[index].disabled) {
      stopRest();
      return;
    }
    if (resting.current && sameRest(resting.current, index, point)) {
      resting.current.last = point;
      return;
    }
    stopRest();
    const pending = { index, origin: point, last: point };
    resting.current = pending;
    const delay = hoverDelay || 340;
    const line = modal.current?.querySelector('[data-index="' + index + '"] .cw-progress');
    // Too short to show progress for: it would end before it starts.
    if (line && animate && delay > 120) {
      progress.current = line.animate(
        [{ transform: "scaleX(0)", opacity: 0 }, { transform: "scaleX(1)", opacity: 1 }],
        { duration: delay - 60, delay: 60, easing: "ease-out", fill: "forwards" },
      );
    }
    timer.current = window.setTimeout(() => {
      if (resting.current === pending && !!drag.current === held) enter(index, pending.last);
    }, delay);
  }

  function arm(g: Drag, index: number) {
    g.index = index;
    g.id = menu[index]?.id;
    setHot(index);
    rest(index, g.last, true);
  }

  function down(e: PointerEvent<HTMLDialogElement>) {
    stopRest();
    returned.current = -1;
    if (e.button !== 0 || drag.current || done.current) return;
    if (!(e.target as Element).closest("[data-index]")) { finish(); return; }
    const index = indexOf(e.target);
    if (menu[index]?.disabled) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    const point = client(e);
    const g = { pointer: e.pointerId, start: point, last: point, moved: false, blocked: false, index };
    drag.current = g;
    arm(g, index);
  }

  function hit(point: Point) {
    return locate(dial, menu.length, point, !!drag.current);
  }

  function move(e: PointerEvent<HTMLDialogElement>) {
    const point = client(e);
    const g = drag.current;
    if (!g) {
      const index = indexOf(e.target);
      if (child && pointerBack.current && e.pointerType === "mouse" && reversing(dial, menu.length, point)) {
        back();
        return;
      }
      setHot(index);
      if (index !== returned.current) returned.current = -1;
      if (e.pointerType === "mouse" && !e.buttons && index !== returned.current) rest(index, point, false);
      else stopRest();
      return;
    }
    if (g.pointer !== e.pointerId) return;
    g.last = point;
    if (!g.moved && Math.hypot(point.x - g.start.x, point.y - g.start.y) < 6) return;
    g.moved = true;
    const index = hit(point);
    if (g.returned !== undefined && index === g.returned) return;
    g.returned = undefined;
    if (child && reversing(dial, menu.length, point)) { back(); return; }
    if (index >= 0) g.blocked = false;
    if (index !== g.index) arm(g, index);
    else rest(index, point, true);
  }

  // Behaves like hovering, and like letting go of a drag on that spot.
  outside.current = (kind, point) => {
    if (done.current) return;
    const index = locate(dial, menu.length, point, true);
    if (kind === "over") {
      if (child && reversing(dial, menu.length, point)) { back(); return; }
      setHot(index);
      if (index !== returned.current) returned.current = -1;
      if (index >= 0 && index !== returned.current) rest(index, point, false);
      else stopRest();
      return;
    }
    if (index >= 0) activate(index, point);
    // Files dropped beside the formats: nothing to convert them to.
    else if (kind === "drop") finish();
  };

  function center(keyboard: boolean) {
    if (parent && hasDefault) finish(parent.id);
    else if (child) back(keyboard);
    else finish();
  }

  function up(e: PointerEvent<HTMLDialogElement>) {
    const g = drag.current;
    if (!g || e.pointerId !== g.pointer) return;
    const point = client(e);
    const index = hit(point);
    abort();
    if (g.blocked) return;
    if (!g.moved && g.index === -1) {
      const target = document.elementFromPoint(point.x, point.y);
      if (target?.closest('[data-index="-1"]') && Math.hypot(point.x - g.start.x, point.y - g.start.y) < 6) center(false);
      return;
    }
    activate(index, point, g);
  }

  function key(e: KeyboardEvent<HTMLDialogElement>) {
    stopRest();
    e.stopPropagation();
    const index = indexOf(e.target);
    if (e.key === "Escape" || e.key === "Backspace") {
      e.preventDefault();
      abort();
      if (child) back(true);
      else if (e.key === "Escape") finish();
    } else if (e.key === "ArrowLeft" && child) {
      e.preventDefault();
      abort();
      back(true);
    } else if (e.key === "ArrowRight" && menu[index]?.children?.length) {
      e.preventDefault();
      abort();
      enter(index);
    } else if (e.key.startsWith("Arrow") || e.key === "Tab") {
      e.preventDefault();
      const reverse = e.key === "ArrowUp" || e.key === "ArrowLeft" || (e.key === "Tab" && e.shiftKey);
      focus(nextEnabled(menu, index, reverse ? -1 : 1));
    }
  }

  function draw(frame: Dial, options: readonly WheelItem[], ghost = false) {
    const sub = !ghost && child;
    const values = sub && options.some(option => option.label.includes("%"));
    const edge = !!frame.cards;
    const index = ghost ? -1 : hot;
    const active = options[index];
    const heading = sub ? parent?.label : title;
    const small = sub ? (hasDefault ? parent?.defaultLabel ?? labels.options : labels.back) : active?.label ?? subtitle;
    return <div key={ghost ? "trail" : levels.map(l=>l.id).join("/") || "main"}
      className={"cw-dial" + (ghost ? " cw-ghost" : "") + (sub ? " cw-child" : "") + (edge ? " cw-edge" : "")}
      inert={ghost} aria-hidden={ghost || undefined} role="group" aria-label={labels.targets}
      style={{ left: frame.x, top: frame.y, width: frame.size }}>
      <button type="button" className="cw-hub" data-index={ghost ? undefined : -1}
        aria-label={(sub ? (hasDefault ? small : labels.back) : labels.cancel) + " · " + heading}
        onFocus={() => setHot(-1)} onClick={e => { if (!e.detail) { center(true); } }}>
        {!sub && <span aria-hidden="true" className={"cw-thumb" + (stacked ? " cw-stack" : "")}>
          {thumbnail ?? (stacked ? <Files /> : <File />)}
        </span>}
        <b dir="auto">{heading}</b>
        <small dir="auto">{small}</small>
      </button>
      {options.map((item, i) => {
        const shape = sector(frame, i, options.length);
        const card = edge && frame.cards?.[i];
        const returning = sub && i === options.length - 1;
        const Icon = item.openOnClick ? Ellipsis : icons[item.id] ?? File;
        const more = !!item.children?.length;
        const style = card ? { left: card.x - frame.x + frame.size / 2, top: card.y - frame.y + frame.size / 2, height: card.height }
          : { clipPath: shape.clip };
        return <button key={returning ? "back" : "item:" + item.id} type="button"
          className={"cw-slice" + (index === i ? " cw-hit" : "") + (returning ? " cw-back" : "")}
          style={style} data-index={ghost ? undefined : i} disabled={item.disabled}
          aria-description={more ? (item.openOnClick ? labels.options : labels.hold) : item.hint}
          onFocus={() => { if (!drag.current) setHot(i); }}
          onClick={e => { if (!e.detail && !drag.current) activate(i); }}>
          <span className={"cw-label" + (item.suggested ? " cw-suggested" : "")} style={card ? {} : {
            ...position(shape.label),
            "--lift-x": Math.sin(shape.angle * Math.PI / 180) * 3 + "px",
            "--lift-y": -Math.cos(shape.angle * Math.PI / 180) * 3 + "px",
          } as CSSProperties}>
            {returning ? <ArrowUp aria-hidden style={{ transform: "rotate(" + frame.back + "deg)" }} />
              : item.icon ?? (!item.detail && !values && <Icon aria-hidden />)}
            <b dir="auto" className={(item.detail || values) && item.label.length <= 4 ? "cw-value" : undefined}>{item.label}</b>
            {item.detail && <em dir="auto">{item.detail}</em>}
            {more && !ghost && <span aria-hidden className="cw-progress" />}
          </span>
          {more && <ChevronUp aria-hidden className="cw-tip" style={card ? {} :
            { ...position(shape.tip), transform: "translate(-50%, -50%) rotate(" + shape.angle + "deg)" }} />}
        </button>;
      })}
    </div>;
  }

  return <dialog ref={modal} className={"zc-wheel" + (animate ? "" : " cw-still")} aria-label={labels.targets}
    onCancel={e => { e.preventDefault(); finish(); }} onKeyDown={key}
    onPointerDown={down} onPointerMove={move} onPointerUp={up}
    onPointerLeave={() => { if (!drag.current) { stopRest(); setHot(-1); } }}
    onScrollCapture={stopRest}
    onPointerCancel={() => finish()} onLostPointerCapture={() => { if (drag.current) finish(); }}
    onContextMenu={e => {
      stopRest();
      e.preventDefault();
      if (drag.current) return;
      const index = indexOf(e.target);
      if (menu[index]?.children?.length) enter(index, client(e));
      else if (child) back();
    }}>
    {child && draw(previousFrame, previousChoices, true)}
    {draw(dial, menu)}
    <div className="cw-hint" role="status"
      style={{ left: view.width / 2, top: Math.min(view.height - 37, Math.max(root.y + root.size / 2, dial.y + dial.size / 2) + 7), maxWidth: view.width - 16 }}>
      <svg viewBox="6 6 52 52" aria-hidden="true"><path d="M17 10H49L53 14V23H24V41H53V50L49 54H17L11 48V16Z" /></svg>
      <span>{hint}{selected?.children?.length && !selected.openOnClick ? " · " + labels.hold : ""}</span>
    </div>
  </dialog>;
}
