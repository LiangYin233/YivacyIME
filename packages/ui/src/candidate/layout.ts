/**
 * Candidate row measurement and greedy page breaking.
 *
 * The window owns pagination: it measures each rendered row and breaks the row
 * into pages that never exceed the surface's maximum width.
 */
import type {
  CandidateItem,
  CandidateIntent,
  CandidateSnapshot,
  CandidateViewport,
  CandidateWindowLimits,
  ScreenRect,
} from "../types";

/** Maps a host-requested candidate id onto the measured page containing it. */
export function initialCandidateNavigation(snapshot: CandidateSnapshot, starts: number[]): CandidateNavigationState {
  const index = snapshot.candidates.findIndex((item) => item.id === snapshot.selected_id);
  return {
    pageIndex: index < 0 ? 0 : Math.max(0, starts.findIndex((end) => end > index) - 1),
    selectedId: index < 0 ? null : snapshot.candidates[index].id,
    navigationId: 0,
  };
}

/**
 * Re-page the current highlight after an anchor-only monitor change.
 *
 * A highlight that the supplied candidates no longer contain cannot survive the
 * layout: the candidates were replaced, not merely re-measured. Return the
 * default highlight instead of keeping an id that matches no row.
 */
export function candidateNavigationForLayout(
  snapshot: CandidateSnapshot,
  starts: number[],
  current: CandidateNavigationState,
  preserveCurrent: boolean,
): CandidateNavigationState {
  const selectedIndex = preserveCurrent
    ? snapshot.candidates.findIndex((item) => item.id === current.selectedId)
    : -1;
  if (!preserveCurrent) return initialCandidateNavigation(snapshot, starts);
  if (selectedIndex < 0) {
    return { ...initialCandidateNavigation(snapshot, starts), navigationId: current.navigationId };
  }
  return {
    ...current,
    pageIndex: Math.max(0, starts.findIndex((end) => end > selectedIndex) - 1),
  };
}

/** Keeps the last usable display limits until a current native response arrives. */
export function updateCandidateWindowLimits(
  current: CandidateWindowLimits,
  resolved: CandidateWindowLimits | null,
): CandidateWindowLimits {
  if (!resolved) return current;
  if (
    current.maxWindowWidth === resolved.maxWindowWidth
    && current.maxWindowHeight === resolved.maxWindowHeight
    && (current.displayBounds === resolved.displayBounds || (current.displayBounds && resolved.displayBounds && sameCandidateAnchor(current.displayBounds, resolved.displayBounds)))
  ) return current;
  return resolved;
}

export type CandidateWindowGeometry = {
  width: number;
  height: number;
  anchor: ScreenRect;
  limits: CandidateWindowLimits;
};

/** Returns whether a native content-size request would repeat the same geometry. */
export function sameCandidateWindowGeometry(
  left: CandidateWindowGeometry | null,
  right: CandidateWindowGeometry,
): boolean {
  return left !== null
    && left.width === right.width
    && left.height === right.height
    && sameCandidateAnchor(left.anchor, right.anchor)
    && left.limits.maxWindowWidth === right.limits.maxWindowWidth
    && left.limits.maxWindowHeight === right.limits.maxWindowHeight;
}

export function sameCandidateAnchor(left: ScreenRect, right: ScreenRect): boolean {
  return left.left === right.left && left.top === right.top && left.right === right.right && left.bottom === right.bottom;
}

/** Returns whether reporting the viewport again would repeat the previous report. */
export function sameCandidateViewport(left: CandidateViewport, right: CandidateViewport): boolean {
  return left.navigation_id === right.navigation_id
    && left.page_index === right.page_index
    && left.selected_id === right.selected_id
    && left.page_starts.length === right.page_starts.length
    && left.page_starts.every((start, index) => start === right.page_starts[index])
    && left.visible_ids.length === right.visible_ids.length
    && left.visible_ids.every((id, index) => id === right.visible_ids[index]);
}

export function candidateLimitsContainAnchor(limits: CandidateWindowLimits, anchor: ScreenRect): boolean {
  const bounds = limits.displayBounds;
  if (!bounds || (anchor.right <= anchor.left && anchor.bottom <= anchor.top)) return false;
  const x = (anchor.left + anchor.right) / 2, y = (anchor.top + anchor.bottom) / 2;
  return x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom;
}

export function candidateRowKey(item: CandidateItem): string {
  return JSON.stringify([item.text, item.annotation ?? ""]);
}

/** Recently measured rows kept across candidate lists. */
const ROW_WIDTH_CACHE_CAPACITY = 8192;

/**
 * Keeps measured row widths across candidate lists.
 *
 * The key ignores ids and selection because none of them change a
 * row's width, so the same text reuses its width in a later composition.
 * Insertion order doubles as recency: a hit moves its key to the back and the
 * least recently used key leaves once the cache is full.
 */
export class CandidateRowWidths {
  private readonly widths = new Map<string, number>();
  private readonly capacity: number;

  constructor(capacity: number = ROW_WIDTH_CACHE_CAPACITY) {
    this.capacity = capacity;
  }

  get(key: string): number | undefined {
    const width = this.widths.get(key);
    if (width === undefined) return undefined;
    this.widths.delete(key);
    this.widths.set(key, width);
    return width;
  }

  has(key: string): boolean {
    return this.widths.has(key);
  }

  set(key: string, width: number): void {
    this.widths.delete(key);
    this.widths.set(key, width);
    while (this.widths.size > this.capacity) {
      const oldest = this.widths.keys().next();
      if (oldest.done) return;
      this.widths.delete(oldest.value);
    }
  }

  clear(): void {
    this.widths.clear();
  }
}

export type CandidateNavigationState = {
  pageIndex: number;
  selectedId: number | null;
  navigationId: number;
};

export type CandidatePageLayout = {
  candidates: CandidateItem[];
  limits: CandidateWindowLimits;
  candidatesPerPage: number;
  starts: number[];
};

/** A complete page is retained as one unit, including throughout fade-out. */
export type CandidatePresentation = CandidatePageLayout & {
  snapshot: CandidateSnapshot;
  navigation: CandidateNavigationState;
};

export function candidatePresentation(
  snapshot: CandidateSnapshot,
  layout: CandidatePageLayout | null,
  limits: CandidateWindowLimits,
  navigation: CandidateNavigationState,
): CandidatePresentation | null {
  if (
    !snapshot.visible || snapshot.candidates.length === 0
    || layout?.candidates !== snapshot.candidates || layout.limits !== limits
  ) return null;
  const [start, end] = pageRange(layout.starts, navigation.pageIndex);
  if (end <= start) return null;
  return { ...layout, snapshot, navigation };
}

/**
 * Apply and acknowledge one ordered intent, including a move at a page boundary.
 * A page turn highlights the first candidate of the new page; a clamped turn
 * keeps the current highlight.
 */
export function applyCandidateIntent(
  current: CandidateNavigationState,
  starts: number[],
  candidates: CandidateItem[],
  intent: CandidateIntent,
): CandidateNavigationState {
  if (intent.navigation_id <= current.navigationId || starts.length < 2) return current;
  const count = starts.length - 1;
  const index = Math.min(Math.max(current.pageIndex, 0), count - 1);
  const [start] = pageRange(starts, index);
  if ("page" in intent.nav) {
    const pageIndex = Math.min(Math.max(index + intent.nav.page.delta, 0), count - 1);
    return {
      pageIndex,
      selectedId: pageIndex === index ? current.selectedId : candidates[starts[pageIndex]].id,
      navigationId: intent.navigation_id,
    };
  }
  const selectedIndex = current.selectedId === null ? start
    : candidates.findIndex((item) => item.id === current.selectedId);
  const candidateIndex = Math.min(Math.max(selectedIndex + intent.nav.move.delta, 0), candidates.length - 1);
  const pageIndex = starts.findIndex((end) => end > candidateIndex) - 1;
  return { pageIndex, selectedId: candidates[candidateIndex].id, navigationId: intent.navigation_id };
}

/**
 * Horizontal metrics the paging budget is measured against.
 *
 * They mirror `styles/_candidate.scss`; `layout.test.mjs` parses the stylesheet
 * and fails when these numbers and the rules disagree, so a padding or gap
 * change cannot silently shift where pages break.
 */
export const CANDIDATE_METRICS = {
  /** `.candidate-frame { padding: 18px 20px 28px }` on both sides. */
  framePaddingX: 40,
  /** `.candidate-surface { padding: 5px 8px 6px }` horizontal padding. */
  surfacePaddingX: 16,
  /** `.candidate-surface { border: 1px }` on both sides. */
  surfaceBorderX: 2,
  /** `.candidate-toolbar { gap: 7px }` between the list and the page controls. */
  toolbarGap: 7,
  /** `.candidate-page-controls`: two 20px buttons and a 32px indicator. */
  pageControlsReserve: 72,
  /** `.candidate-row + .candidate-row { margin-left: 2px }`. */
  rowGap: 2,
} as const;
/** Narrowest surface the candidate window renders, in CSS pixels. */
export const MIN_SURFACE_WIDTH = 280;
/** Default window limit used by the browser preview before native bounds exist. */
const DEFAULT_SURFACE_MAX_WIDTH = 1024;
/** Widest candidate list that fits the supplied native window width. */
export function candidateListBudget(maxWindowWidth: number): number {
  const { framePaddingX, surfacePaddingX, surfaceBorderX, toolbarGap, pageControlsReserve } =
    CANDIDATE_METRICS;
  const surfaceWidth = Math.max(0, maxWindowWidth - framePaddingX);
  return Math.max(1, surfaceWidth - surfacePaddingX - surfaceBorderX - toolbarGap - pageControlsReserve);
}

export const DEFAULT_WINDOW_MAX_WIDTH = DEFAULT_SURFACE_MAX_WIDTH + CANDIDATE_METRICS.framePaddingX;
const LIST_BUDGET = candidateListBudget(DEFAULT_WINDOW_MAX_WIDTH);

/**
 * Breaks rows into pages of at most `candidatesPerPage` and `budget` width,
 * continuing the supplied breaks from `pageStart`.
 *
 * Returns the start index of every page plus a final sentinel equal to the row
 * count, so `starts[i]..starts[i + 1]` is page `i` and the page count is
 * `starts.length - 1`. A page always holds at least one row.
 */
function breakPages(
  rowWidths: number[],
  budget: number,
  candidatesPerPage: number,
  pageStart: number,
  starts: number[],
): number[] {
  let start = pageStart;
  let width = 0;
  for (let index = pageStart; index < rowWidths.length; index += 1) {
    const rowWidth = rowWidths[index];
    const withGap = width === 0 ? rowWidth : width + CANDIDATE_METRICS.rowGap + rowWidth;
    if (index - start >= candidatesPerPage || (width > 0 && withGap > budget)) {
      starts.push(index);
      start = index;
      width = rowWidth;
    } else {
      width = withGap;
    }
  }
  starts.push(rowWidths.length);
  return starts;
}

/** Greedy page breaks over every measured row width. Empty input has no pages. */
export function computePageStarts(rowWidths: number[], budget = LIST_BUDGET, candidatesPerPage = 7): number[] {
  if (rowWidths.length === 0) return [];
  return breakPages(rowWidths, budget, candidatesPerPage, 0, [0]);
}

/** Reads the widths of the hidden measurement rows, in order. */
export function measureRowWidths(container: HTMLElement | null): number[] {
  if (!container) return [];
  return Array.from(container.children, (child) =>
    Math.ceil(child.getBoundingClientRect().width),
  );
}

/**
 * Re-breaks pages after rows were appended to the list `previousStarts` covers.
 *
 * Only the final page can absorb new rows, so the earlier breaks stay valid and
 * the scan restarts at that page's first row. The result equals
 * `computePageStarts` over the extended list whenever the previous starts were
 * produced by that function for a prefix of the same rows.
 */
export function extendPageStarts(
  previousStarts: number[],
  rowWidths: number[],
  budget = LIST_BUDGET,
  candidatesPerPage = 7,
): number[] {
  if (previousStarts.length < 2) return computePageStarts(rowWidths, budget, candidatesPerPage);
  return breakPages(
    rowWidths,
    budget,
    candidatesPerPage,
    previousStarts[previousStarts.length - 2],
    previousStarts.slice(0, -1),
  );
}

/** Returns the inclusive-exclusive index range of `pageIndex`. */
export function pageRange(pageStarts: number[], pageIndex: number): [number, number] {
  if (pageStarts.length < 2) return [0, 0];
  const page = Math.min(Math.max(pageIndex, 0), pageStarts.length - 2);
  return [pageStarts[page], pageStarts[page + 1]];
}
