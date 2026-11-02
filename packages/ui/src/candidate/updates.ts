import type { CandidateItem, CandidateSnapshot, CandidateStateUpdate, ScreenRect } from "../types";
import { sameCandidateAnchor } from "./layout";

/** The ordered native stream, including batches received before its first snapshot. */
export class CandidateUpdates {
  private pendingState: { state: CandidateStateUpdate; native_revision: number } | null = null;
  private pendingAppends: { candidates: CandidateItem[]; native_revision: number }[] = [];

  constructor(public snapshot: CandidateSnapshot) {}

  replace(incoming: CandidateSnapshot): CandidateSnapshot | null {
    if (incoming.native_revision !== undefined && this.snapshot.native_revision !== undefined
        && incoming.native_revision <= this.snapshot.native_revision) return null;
    let next = incoming;
    const incomingRevision = incoming.native_revision ?? 0;
    if (this.pendingState && this.pendingState.native_revision > incomingRevision) {
      next = { ...next, ...this.pendingState.state, native_revision: this.pendingState.native_revision };
    }
    this.pendingState = null;
    for (const append of this.pendingAppends.splice(0)) {
      if (append.native_revision > incomingRevision) {
        next = {
          ...next,
          native_revision: Math.max(next.native_revision ?? 0, append.native_revision),
          candidates: [...next.candidates, ...append.candidates],
        };
      }
    }
    return this.snapshot = next;
  }

  updateState(state: CandidateStateUpdate, nativeRevision: number): CandidateSnapshot | null {
    const current = this.snapshot;
    if (current.native_revision === undefined && current.candidates.length === 0) {
      if (!this.pendingState || this.pendingState.native_revision < nativeRevision) {
        this.pendingState = { state, native_revision: nativeRevision };
      }
      return null;
    }
    if (current.native_revision !== undefined && nativeRevision <= current.native_revision) return null;
    return this.snapshot = { ...current, ...state, native_revision: nativeRevision };
  }

  append(candidates: CandidateItem[], nativeRevision: number): CandidateSnapshot | null {
    const current = this.snapshot;
    if (nativeRevision <= (current.native_revision ?? 0)) return null;
    if (current.native_revision === undefined && current.candidates.length === 0) {
      this.pendingAppends.push({ candidates, native_revision: nativeRevision });
      return null;
    }
    return this.snapshot = {
      ...current, native_revision: nativeRevision, candidates: [...current.candidates, ...candidates],
    };
  }

  updateAnchor(anchor: ScreenRect, revision: number): CandidateSnapshot | null {
    const current = this.snapshot;
    if (!current.visible || current.candidates.length === 0 || sameCandidateAnchor(current.anchor, anchor)) return null;
    return this.snapshot = { ...current, anchor, native_revision: revision };
  }
}
