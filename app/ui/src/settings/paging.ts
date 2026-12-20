import { MAX_USER_DICTIONARY_PAGE_SIZE } from "../runtimeContracts";

/** Number of pages shown for a user dictionary or override total. */
export function pageCountFor(totalCount: number): number {
  return Math.ceil(Math.max(0, totalCount) / MAX_USER_DICTIONARY_PAGE_SIZE);
}

/** Clamps a requested page index into the pages available for a total. */
export function clampPageIndex(pageIndex: number, totalCount: number): number {
  return Math.min(Math.max(pageIndex, 0), Math.max(0, pageCountFor(totalCount) - 1));
}
