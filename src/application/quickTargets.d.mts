import type { AppCapabilitiesDto, FileMetadata, OptionValue } from "./converterTypes";
export interface QuickTarget {
  id: string;
  label: string;
  hint?: string;
  defaultLabel?: string;
  detail?: string;
  suggested?: boolean;
  children?: QuickTarget[];
  openOnClick?: boolean;
  disabled?: boolean;
}
/** delay: milliseconds before a submenu opens on hover; -1 only on hold or right-click. */
export type WheelPreferences = { v?: number; delay:number; slots:string[]; hints:boolean; animation:boolean; size:number };
export const sizes: number[];
export const delays: number[];
export const familySlots: Record<"audio" | "video", string[]>;
export const wheelKey:string;
export const defaultWheel:WheelPreferences;
export function loadPreferences(): WheelPreferences;
export function assignSlot(slots:string[],index:number,target:string):string[];
export function wheelFormats(caps: AppCapabilitiesDto | null, family?: string):string[];
export function quickTargets(caps: AppCapabilitiesDto, files: FileMetadata[], clipboard: boolean, more: string, lossless: string, prefs?:WheelPreferences, text?: Record<string,string>): {
  items: QuickTarget[];
  actions: Map<string, {target: string; ffmpeg: boolean; options: Record<string, OptionValue>}>;
};
