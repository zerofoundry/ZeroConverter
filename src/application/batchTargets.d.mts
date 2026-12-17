import type { AppCapabilitiesDto, OptionValue } from "./converterTypes";
import type { OptionValues } from "./outputOptions.mjs";
import type { PendingFile } from "./converterStore";

export type TargetRow = { base: string; target: string; allowed: string[]; valid: boolean };
export type TargetRows = ReadonlyMap<string, TargetRow>;
export function planTargets(
  caps: AppCapabilitiesDto | null,
  files: PendingFile[],
  format: string,
  families: Record<string, string>,
  mixed: boolean,
): {
  rows: TargetRows;
  groups: Array<{ family: string; target: string }>;
  custom: number;
};
export function commonTargets(rows: TargetRows, ids: ReadonlySet<string>): string[];
export function assignTarget(
  files: PendingFile[],
  rows: TargetRows,
  ids: ReadonlySet<string>,
  target: string,
): PendingFile[];
export const iconSizes: number[];
export function conversionOptions(
  caps: AppCapabilitiesDto | null,
  family: string,
  target: string,
  values: OptionValues,
  iconSize?: number,
): Record<string, OptionValue>;
