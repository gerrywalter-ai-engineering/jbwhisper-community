/**
 * One render per diagram, however many places show it.
 *
 * The answer window draws each diagram up to three times — the thumbnail in its
 * question field, the full view under it, and the overview strip — and Mermaid's
 * parse-and-render is the expensive step. This keeps the result (or the
 * failure) per key, shares the in-flight promise between callers that ask at
 * the same moment, and lets a component that mounts later read a finished SVG
 * synchronously, so an expanded view never flashes its source first.
 *
 * Generic over the renderer so it holds no reference to Mermaid: the parser
 * stays behind the component's dynamic import.
 */

export type RenderSvg = (source: string) => Promise<string>;

export type SettledSvg = { ok: true; svg: string } | { ok: false };

export interface SvgCache {
  /** Render once per key; later calls get the same promise. Rejects on failure. */
  get(key: string, source: string): Promise<string>;
  /** The finished result for a key, or `undefined` while pending or unknown. */
  peek(key: string): SettledSvg | undefined;
  readonly size: number;
}

/**
 * @param limit How many pictures to keep. The answer stack holds a handful of
 *   blocks, so the default comfortably covers everything on screen; the oldest
 *   are dropped first.
 */
export function createSvgCache(render: RenderSvg, limit = 24): SvgCache {
  const pending = new Map<string, Promise<string>>();
  const settled = new Map<string, SettledSvg>();

  function evict(): void {
    while (pending.size > limit) {
      const oldest = pending.keys().next().value as string;
      pending.delete(oldest);
      settled.delete(oldest);
    }
  }

  return {
    get(key, source) {
      const known = pending.get(key);
      if (known) return known;
      const promise = render(source).then(
        (svg) => {
          if (pending.get(key) === promise) settled.set(key, { ok: true, svg });
          return svg;
        },
        (error: unknown) => {
          // A failure is cached too: a source Mermaid refused once it will
          // refuse again, and the thumbnail and full view should not each pay
          // for finding that out.
          if (pending.get(key) === promise) settled.set(key, { ok: false });
          throw error;
        },
      );
      pending.set(key, promise);
      evict();
      return promise;
    },
    peek(key) {
      return settled.get(key);
    },
    get size() {
      return pending.size;
    },
  };
}
