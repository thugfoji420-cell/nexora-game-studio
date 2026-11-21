import { getAssetThumbnail } from "./assets";

/**
 * Library thumbnails are fetched one row at a time, four at a time.
 *
 * A big library mounts hundreds of rows; asking the backend for every thumbnail
 * at once would flood the IPC bridge and decode images the user never scrolls
 * to. Cards only request their own thumbnail once they are near the viewport
 * (see `AssetThumbnail`), and this module keeps the in-flight set small and the
 * results cached for the session.
 */
const MAX_CONCURRENT_REQUESTS = 4;

const cache = new Map<string, Promise<string>>();
const waiting: Array<() => void> = [];
let active = 0;

const acquire = (): Promise<void> => {
  if (active < MAX_CONCURRENT_REQUESTS) {
    active += 1;
    return Promise.resolve();
  }
  return new Promise<void>((resolve) => {
    waiting.push(() => {
      active += 1;
      resolve();
    });
  });
};

const release = (): void => {
  active -= 1;
  waiting.shift()?.();
};

/** Cached thumbnail for an asset, or a request that joins the queue. */
export const loadAssetThumbnail = (assetId: string): Promise<string> => {
  const cached = cache.get(assetId);
  if (cached) return cached;

  const request = (async () => {
    await acquire();
    try {
      return await getAssetThumbnail(assetId);
    } finally {
      release();
    }
  })();

  cache.set(assetId, request);
  // A missing master or a decode failure is not cached: the file may be restored
  // and the row should recover on its next attempt.
  request.catch(() => cache.delete(assetId));
  return request;
};

/** A short, human message for a thumbnail failure. */
export const presentThumbnailError = (error: unknown): string => {
  const message = error instanceof Error ? error.message : String(error ?? "");
  if (message.includes("master file is missing")) return "File missing";
  if (message.includes("too large to thumbnail")) return "Too large to preview";
  if (message.includes("cannot be decoded")) return "Cannot be decoded";
  if (message.includes("only image assets")) return "No thumbnail for this asset";
  return "Preview unavailable";
};

/** Drops cached data URLs (used after a bulk delete or import reload). */
export const clearAssetThumbnailCache = (): void => {
  cache.clear();
};
