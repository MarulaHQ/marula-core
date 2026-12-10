// Type declarations for suite-registry-core.cjs. The pure registry rules live
// in CommonJS so the stdlib-only checkers can share them; this keeps an editor
// or a `tsc` run from reporting implicit `any` at the import.

export interface QuarantineEntry {
  id: string;
  /** File under e2e/flows/ carrying the matching @quarantine:<id> tag. */
  spec: string;
  owner: string;
  reason: string;
  /** YYYY-MM-DD. The day it names is still live; the next day fails the run. */
  expires: string;
}

export interface QuarantineValidation {
  ok: boolean;
  problems: string[];
  entries: QuarantineEntry[];
}

export interface Surface {
  id: string;
  description: string;
  /** Product-code globs that select this surface. */
  paths: string[];
  /** True for a surface no product path selects (suite-wide specs). */
  crossCutting?: boolean;
}

export interface SurfaceMap {
  watch: { roots: string[]; note?: string };
  shared: { paths: string[]; reason?: string };
  surfaces: Surface[];
  _note?: string;
}

export interface SurfaceValidation {
  ok: boolean;
  problems: string[];
  surfaces: Surface[];
  shared: string[];
}

export type PathVerdict =
  | { kind: "shared"; surfaces: string[] }
  | { kind: "spec"; surfaces: string[]; spec: string }
  | { kind: "surface"; surfaces: string[] }
  | { kind: "unclassified"; surfaces: string[] }
  | { kind: "ignored"; surfaces: string[] };

export interface Selection {
  specs: string[];
  selectedSpecs: string[];
  surfaces: string[];
  unclassified: string[];
  shared: boolean;
}

export const QUARANTINE_TAG_PREFIX: string;
export const SURFACE_TAG_PREFIX: string;
export function quarantineTag(id: string): string;
export function surfaceTag(id: string): string;
export function today(now?: Date): string;
export function isDate(value: unknown): boolean;
export function validateQuarantine(parsed: unknown, file?: string): QuarantineValidation;
export function isExpired(entry: QuarantineEntry, currentDay: string): boolean;
export function findQuarantineEntry(
  entries: QuarantineEntry[],
  tags: string[] | undefined,
): QuarantineEntry | undefined;
export function findQuarantineEntries(
  entries: QuarantineEntry[],
  tags: string[] | undefined,
): QuarantineEntry[];
export function unknownQuarantineTags(entries: QuarantineEntry[], tags: string[] | undefined): string[];
export function describeQuarantine(entry: QuarantineEntry): string;
export function validateSurfaceMap(parsed: unknown, file?: string): SurfaceValidation;
export function globToRegExp(glob: string): RegExp;
export function matchesGlob(file: string, glob: string): boolean;
export function matchesAny(file: string, globs: string[]): boolean;
export function surfaceTagsInSource(source: string): string[];
export function quarantineTagsInSource(source: string): string[];
export function classifyPath(file: string, map: SurfaceMap): PathVerdict;
export function selectSpecs(
  changed: string[],
  map: SurfaceMap,
  specsBySurface: Record<string, string[]>,
  allSpecs: string[],
): Selection;
