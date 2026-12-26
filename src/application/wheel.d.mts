export type Point = { x: number; y: number };
export type Viewport = { width: number; height: number };
export type Dial = Point & {
  size: number;
  back: number | null;
  cards: (Point & { height: number })[] | null;
};
type Choice = { id: string; disabled?: boolean; openOnClick?: boolean; children?: readonly Choice[] };
export function mainDial(view: Viewport, anchor?: Point, scale?: number): Dial;
export function childDial(view: Viewport, parent: Dial, origin: Point, count: number, axis?: number, scale?: number): Dial;
export function sector(dial: Dial, index: number, count: number): {
  angle: number; label: Point; tip: Point; clip: string;
};
export function locate(dial: Dial, count: number, point: Point, dragging?: boolean): number;
export function sameRest(start: {index:number; origin:Point} | null, index:number, point:Point): boolean;
export function reversing(dial: Dial, count: number, point: Point): boolean;
export function nextEnabled(items: readonly Choice[], current: number, direction: 1 | -1): number;
export function release(
  gesture: { blocked: boolean; index: number; id?: string }, index: number,
  items: readonly Choice[], child: boolean,
): "none" | "back" | "open" | "choose";
