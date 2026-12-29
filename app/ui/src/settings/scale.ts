/** Sizes in MiB for a slider: four steps for every doubling, but none under 4. */
export function sizes(least: number, most: number): Array<number> {
  const found: Array<number> = [];
  for (let size = least; size < most; size += Math.max(4, 2 ** Math.floor(Math.log2(size)) / 4)) {
    found.push(size);
  }
  return [...found, most];
}

/** Where the size nearest to this one is. */
export function placeOf(size: number, all: ReadonlyArray<number>): number {
  let best = 0;
  for (const [at, other] of all.entries()) {
    if (Math.abs(other - size) < Math.abs((all[best] ?? 0) - size)) {
      best = at;
    }
  }
  return best;
}
