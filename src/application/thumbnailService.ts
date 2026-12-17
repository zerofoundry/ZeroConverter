import { useState, useEffect } from "react";
import { thumbnailGateway } from "../platform/tauri/thumbnailGateway";
import { createThumbnailCache } from "./thumbnailCache.mjs";

const THUMB_SIZE = 200;

/**
 * Mount-settle delay in milliseconds.
 * Components that mount during fast scrolling will unmount before this
 * timer fires, preventing the backend IPC call from ever being sent.
 */
const SETTLE_DELAY_MS = 150;

// ─── Debug Stats ─────────────────────────────────────────────────────

export const thumbnailDebugStats = {
  requestThumbnailCalls: 0,
  completedCacheHits: 0,
  inFlightJoins: 0,
  gatewayCallsStarted: 0,
  failures: 0,
};

export function getThumbnailDebugStats() {
  return { ...thumbnailDebugStats };
}

export function resetThumbnailDebugStats() {
  thumbnailDebugStats.requestThumbnailCalls = 0;
  thumbnailDebugStats.completedCacheHits = 0;
  thumbnailDebugStats.inFlightJoins = 0;
  thumbnailDebugStats.gatewayCallsStarted = 0;
  thumbnailDebugStats.failures = 0;
}

// ─── Caches ──────────────────────────────────────────────────────────

/**
 * Completed thumbnail asset URLs, by size and path. Bounded (least recently
 * used first), and forgotten when a file is added again (`forgetThumbnails`).
 */
const THUMBNAIL_CACHE_CAPACITY = 2000;
const thumbnailCache = createThumbnailCache(THUMBNAIL_CACHE_CAPACITY);

/**
 * In-flight backend requests, keyed by composite thumbnail key.
 * Multiple callers for the same key share a single Promise,
 * preventing duplicate IPC calls during fast mount/unmount cycles.
 */
const inFlightThumbnails = new Map<string, Promise<string>>();

// ─── Key ─────────────────────────────────────────────────────────────

/** Build a composite cache key from request parameters. */
function thumbnailKey(path: string, size: number, cacheKeyHint?: string | null): string {
  return `${size}::${cacheKeyHint ?? ""}::${path}`;
}

// ─── Service API ─────────────────────────────────────────────────────

/** Check if a thumbnail is already cached (synchronous). */
export function getCachedThumbnail(path: string): string | undefined {
  return thumbnailCache.get(THUMB_SIZE, path);
}

/**
 * Forget what is known about these files, so the next preview asks the backend
 * (whose cache follows the file's size and modification time). Called when
 * files are added, so a file re-exported under the same name shows its new
 * content.
 */
export function forgetThumbnails(paths: string[]): void {
  thumbnailCache.forget(paths);
  for (const path of paths) {
    for (const size of [THUMB_SIZE, 512, 2048]) inFlightThumbnails.delete(thumbnailKey(path, size));
  }
}

/**
 * Request a thumbnail from the backend cache.
 * Returns cached result if available, deduplicates in-flight requests,
 * and cleans up the in-flight entry on resolve/reject.
 */
export async function requestThumbnail(path: string, size = THUMB_SIZE): Promise<string> {
  thumbnailDebugStats.requestThumbnailCalls++;

  const key = thumbnailKey(path, size);

  // 1. Check completed cache
  const cached = thumbnailCache.get(size, path);
  if (cached) {
    thumbnailDebugStats.completedCacheHits++;
    return cached;
  }

  // 2. Join existing in-flight request if one exists
  const existing = inFlightThumbnails.get(key);
  if (existing) {
    thumbnailDebugStats.inFlightJoins++;
    return existing;
  }

  // 3. Start new backend request and store the shared promise
  thumbnailDebugStats.gatewayCallsStarted++;
  // An answer for a file forgotten meanwhile (added again) is returned to its
  // caller but not remembered.
  const ticket = thumbnailCache.ticket(size, path);
  const promise = thumbnailGateway
    .getOrCreateThumbnailAsset(path, size)
    .then((result) => {
      thumbnailCache.set(size, path, result.asset_url, ticket);
      return result.asset_url;
    })
    .catch((err) => {
      thumbnailDebugStats.failures++;
      throw err;
    })
    .finally(() => {
      // Always clean up the in-flight entry so future callers
      // can retry on failure or get a fresh completed-cache hit
      // (unless a newer request for the same file took its place).
      if (inFlightThumbnails.get(key) === promise) inFlightThumbnails.delete(key);
    });

  inFlightThumbnails.set(key, promise);
  return promise;
}

// ─── React Hook ──────────────────────────────────────────────────────

/**
 * Lazy thumbnail hook with mount-settle delay and stale-state guard.
 *
 * - Returns synchronous cache hit immediately (no delay).
 * - For cache misses, waits SETTLE_DELAY_MS before requesting.
 * - If the component unmounts or the path changes before the delay
 *   completes, the backend call is never initiated.
 * - Once an IPC call has started, it is NOT cancelled (Tauri IPC calls
 *   are fire-and-forget), but the stale-state guard prevents setState
 *   on an unmounted component.
 * - In-flight deduplication ensures that even if the same path is
 *   requested by multiple visible components simultaneously, only one
 *   backend call is made.
 *
 * @returns A URL for this path, undefined while waiting or skipped, null on failure.
 */
export function useThumbnail(src: string | undefined, size: 200 | 512 | 2048 = THUMB_SIZE): string | null | undefined {
  const [preview, setPreview] = useState<{ src: string; size: number; url: string | null }>();

  useEffect(() => {
    if (!src) {
      setPreview(undefined);
      return;
    }

    // Synchronous cache hit — no delay needed
    const cached = thumbnailCache.get(size, src);
    if (cached) {
      setPreview({ src, size, url: cached });
      return;
    }
    setPreview(undefined);

    // Mount-settle delay: wait before sending the IPC request.
    // If the component unmounts during this window (e.g. fast scroll),
    // the timer is cleared and the backend call never fires.
    let stale = false;
    const timer = setTimeout(() => {
      if (stale) return;
      requestThumbnail(src, size)
        .then((thumbUrl) => {
          if (!stale) setPreview({ src, size, url: thumbUrl });
        })
        .catch(() => {
          if (!stale) setPreview({ src, size, url: null });
        });
    }, size === 2048 ? 35 : size === 512 ? 70 : SETTLE_DELAY_MS);

    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [src, size]);

  // The first render for a new selection precedes its effect.
  if (!src) return undefined;
  return preview?.src === src && preview.size === size ? preview.url : thumbnailCache.get(size, src);
}
