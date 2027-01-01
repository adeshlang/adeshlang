export interface Place { readonly documentId: string; readonly line: number; readonly character: number }

const LIMIT = 100;
/** Places closer than this are one stop, so that Back leaves the code being read. */
const NEAR_LINES = 8;
const near = (a: Place, b: Place) => a.documentId === b.documentId && Math.abs(a.line - b.line) < NEAR_LINES;

/** Editor positions visited by jumps, with Back and Forward as in a browser. */
export class NavigationHistory {
  private back: Place[] = [];
  private forward: Place[] = [];

  /** Records where a jump starts. */
  leave(from: Place) {
    this.forward = [];
    const last = this.back.at(-1);
    if (last && near(last, from)) this.back.pop();
    this.back.push(from);
    if (this.back.length > LIMIT) this.back.shift();
  }

  goBack(from: Place): Place | null { return this.move(this.back, this.forward, from); }
  goForward(from: Place): Place | null { return this.move(this.forward, this.back, from); }

  private move(source: Place[], other: Place[], from: Place): Place | null {
    let place = source.pop();
    while (place && near(place, from)) place = source.pop();
    if (!place) return null;
    other.push(from);
    return place;
  }

  /** Drops places in files that were closed. */
  keep(openIds: readonly string[]) {
    this.back = this.back.filter(p => openIds.includes(p.documentId));
    this.forward = this.forward.filter(p => openIds.includes(p.documentId));
  }
  clear() { this.back = []; this.forward = []; }
}
