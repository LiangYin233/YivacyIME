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

export function candidateLimitsContainAnchor(limits: CandidateWindowLimits, anchor: ScreenRect): boolean {
  const bounds = limits.displayBounds;
  if (!bounds || (anchor.right <= anchor.left && anchor.bottom <= anchor.top)) return false;
  const x = (anchor.left + anchor.right) / 2, y = (anchor.top + anchor.bottom) / 2;
  return x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom;
}

export function candidateRowKey(item: CandidateItem): string {
  return JSON.stringify([item.text, item.annotation ?? ""]);
}

export type CandidateNavigationState = {
  pageIndex: number;
  selectedId: number | null;
  navigationId: number;
};

export type CandidatePageLayout = {
  snapshot: CandidateSnapshot;
  limits: CandidateWindowLimits;
  starts: number[];
};

/** A complete page is retained as one unit, including throughout fade-out. */
export type CandidatePresentation = CandidatePageLayout & {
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
    || layout?.snapshot !== snapshot || layout.limits !== limits
  ) return null;
  const [start, end] = pageRange(layout.starts, navigation.pageIndex);
  if (end <= start) return null;
  return { ...layout, navigation };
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
  const [start, end] = pageRange(starts, index);
  if ("page" in intent.nav) {
    const pageIndex = Math.min(Math.max(index + intent.nav.page.delta, 0), count - 1);
    return {
      pageIndex,
      selectedId: pageIndex === index ? current.selectedId : candidates[starts[pageIndex]].id,
      navigationId: intent.navigation_id,
    };
  }
  const position = current.selectedId === null ? 0
    : candidates.findIndex((item) => item.id === current.selectedId) - start + 1;
  const target = (position > 0 ? position : 1) + intent.nav.move.delta;
  let pageIndex = index;
  let candidateIndex = Math.min(Math.max(start + target - 1, start), end - 1);
  if (target < 1 && index > 0) {
    pageIndex -= 1;
    candidateIndex = starts[index] - 1;
  } else if (target > end - start && index + 1 < count) {
    pageIndex += 1;
    candidateIndex = starts[pageIndex];
  }
  return { pageIndex, selectedId: candidates[candidateIndex]?.id ?? null, navigationId: intent.navigation_id };
}

/** Default window limit used by the browser preview before native bounds exist. */
const DEFAULT_SURFACE_MAX_WIDTH = 1024;
/** `.candidate-frame { padding-left/right: 20px }`. */
export const CANDIDATE_FRAME_PADDING_X = 40;
/** `.candidate-surface { padding: 5px 8px 6px }` horizontal padding. */
const SURFACE_PADDING_X = 16;
/** `.candidate-surface { border: 1px }` on both sides. */
const SURFACE_BORDER_X = 2;
/** `.candidate-toolbar { gap: 7px }` between the list and the page indicator. */
const TOOLBAR_GAP = 7;
/** Reserved width for the page indicator, which depends on the page count. */
const INDICATOR_RESERVE = 48;
/** `.candidate-row + .candidate-row { margin-left: 2px }`. */
const ROW_GAP = 2;
/** Candidate rows are numbered with the 1–7 selection keys. */
const MAX_CANDIDATES_PER_PAGE = 7;

/** Widest candidate list that fits the supplied native window width. */
export function candidateListBudget(maxWindowWidth: number): number {
  const surfaceWidth = Math.max(0, maxWindowWidth - CANDIDATE_FRAME_PADDING_X);
  return Math.max(
    1,
    surfaceWidth - SURFACE_PADDING_X - SURFACE_BORDER_X - TOOLBAR_GAP - INDICATOR_RESERVE,
  );
}

export const DEFAULT_WINDOW_MAX_WIDTH = DEFAULT_SURFACE_MAX_WIDTH + CANDIDATE_FRAME_PADDING_X;
const LIST_BUDGET = candidateListBudget(DEFAULT_WINDOW_MAX_WIDTH);

/**
 * Greedy page breaks over measured row widths.
 *
 * Returns the start index of every page plus a final sentinel equal to the row
 * count, so `starts[i]..starts[i + 1]` is page `i` and the page count is
 * `starts.length - 1`. A page always holds at least one row. Returns `[]` for an
 * empty list.
 */
export function computePageStarts(rowWidths: number[], budget = LIST_BUDGET): number[] {
  if (rowWidths.length === 0) return [];
  const starts = [0];
  let width = 0;
  let pageStart = 0;
  for (let index = 0; index < rowWidths.length; index += 1) {
    const rowWidth = rowWidths[index];
    const withGap = width === 0 ? rowWidth : width + ROW_GAP + rowWidth;
    if (
      index - pageStart >= MAX_CANDIDATES_PER_PAGE
      || (width > 0 && withGap > budget)
    ) {
      starts.push(index);
      pageStart = index;
      width = rowWidth;
    } else {
      width = withGap;
    }
  }
  starts.push(rowWidths.length);
  return starts;
}

/** Reads the widths of the hidden measurement rows, in order. */
export function measureRowWidths(container: HTMLElement | null): number[] {
  if (!container) return [];
  return Array.from(container.children, (child) =>
    Math.ceil(child.getBoundingClientRect().width),
  );
}

/** Returns the inclusive-exclusive index range of `pageIndex`. */
export function pageRange(pageStarts: number[], pageIndex: number): [number, number] {
  if (pageStarts.length < 2) return [0, 0];
  const page = Math.min(Math.max(pageIndex, 0), pageStarts.length - 2);
  return [pageStarts[page], pageStarts[page + 1]];
}
