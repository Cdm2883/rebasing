import { call, commands, isTauri } from "@/platform/ipc";

/** Maximum media file size loaded into a preview `Blob` (128 MiB). */
export const MAX_MEDIA_SIZE = 128 * 1024 * 1024;
/** `fs_read_range` per-call cap (`ide_vfs::MAX_RANGE_LEN`). */
const RANGE_CHUNK_SIZE = 1024 * 1024;
/** Concurrent chunk reads per media file. */
const RANGE_CONCURRENCY = 4;

const MAX_CACHED_MEDIA_FILES = 6;
const MAX_CACHED_MEDIA_BYTES = 64 * 1024 * 1024;

const MEDIA_MIMES: Record<string, string> = {
  ".mp4": "video/mp4",
  ".m4v": "video/mp4",
  ".webm": "video/webm",
  ".mov": "video/quicktime",
  ".ogv": "video/ogg",
  ".mp3": "audio/mpeg",
  ".wav": "audio/wav",
  ".ogg": "audio/ogg",
  ".oga": "audio/ogg",
  ".m4a": "audio/mp4",
  ".aac": "audio/aac",
  ".flac": "audio/flac",
  ".opus": "audio/opus",
};

export interface LoadedMedia {
  bytes: Uint8Array;
  mime: string;
}

const mediaBytesCache = new Map<string, { promise: Promise<LoadedMedia>; approxBytes: number }>();
let cachedTotalBytes = 0;

const mediaBlobCache = new Map<string, Promise<string>>();
const activeBlobUrls = new Set<string>();

export function mediaMime(path: string): string | null {
  const base = path.slice(path.lastIndexOf("/") + 1);
  const dot = base.lastIndexOf(".");
  if (dot <= 0) return null;
  return MEDIA_MIMES[base.slice(dot).toLowerCase()] ?? null;
}

export function isMediaPath(path: string): boolean {
  return mediaMime(path) !== null;
}

function decodeBase64Into(b64: string, target: Uint8Array, offset: number): number {
  const bin = atob(b64);
  const end = Math.min(bin.length, target.length - offset);
  for (let i = 0; i < end; i++) {
    target[offset + i] = bin.charCodeAt(i);
  }
  return end;
}

function decodeDataUrlMedia(raw: string, fallbackMime: string): LoadedMedia | null {
  const comma = raw.indexOf(",");
  if (!raw.startsWith("data:") || comma < 0) return null;
  const header = raw.slice(5, comma);
  const b64Index = header.indexOf(";base64");
  const mime = (b64Index >= 0 ? header.slice(0, b64Index) : header) || fallbackMime;
  const body = raw.slice(comma + 1);
  if (b64Index >= 0) {
    const bin = atob(body);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return { bytes, mime };
  }
  const bytes = new TextEncoder().encode(decodeURIComponent(body));
  return { bytes, mime };
}

/** Reads the file again, bypassing the cache (the media viewer owns its `Blob`). */
export async function loadMediaUncached(absPath: string): Promise<LoadedMedia> {
  const mime = mediaMime(absPath);
  if (!mime) throw new Error(`Unsupported media file: ${absPath}`);

  if (!isTauri()) {
    const { docBackend } = await import("@/editor/core/backend");
    const mem = docBackend() as { files?: Map<string, string> };
    const memEntry = mem.files?.get(absPath);
    if (memEntry !== undefined) {
      const parsed = decodeDataUrlMedia(memEntry, mime);
      if (parsed) return parsed;
      const bin = atob(memEntry);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      return { bytes, mime };
    }
  }

  const probe = await call(commands.fsProbe(absPath));
  if (probe.size > MAX_MEDIA_SIZE) {
    throw new Error(`Media file is too large to preview (${Math.round(probe.size / (1024 * 1024))} MiB)`);
  }
  const total = probe.size;
  const bytes = new Uint8Array(total);
  if (total === 0) return { bytes, mime };

  const offsets: number[] = [];
  for (let off = 0; off < total; off += RANGE_CHUNK_SIZE) {
    offsets.push(off);
  }

  let cursor = 0;
  const workers = Array.from({ length: Math.min(RANGE_CONCURRENCY, offsets.length) }, async () => {
    while (cursor < offsets.length) {
      const off = offsets[cursor++]!;
      const len = Math.min(RANGE_CHUNK_SIZE, total - off);
      // oxlint-disable-next-line no-await-in-loop -- bounded worker pool reading range slices
      const chunk = await call(commands.fsReadRange(absPath, off, len));
      decodeBase64Into(chunk.data, bytes, chunk.offset);
    }
  });
  await Promise.all(workers);

  return { bytes, mime };
}

export function readMediaBytes(absPath: string): Promise<LoadedMedia> {
  const hit = mediaBytesCache.get(absPath);
  if (hit) return hit.promise;

  const entry = {
    approxBytes: 0,
    promise: loadMediaUncached(absPath).then((loaded) => {
      entry.approxBytes = loaded.bytes.byteLength;
      cachedTotalBytes += loaded.bytes.byteLength;
      while (
        mediaBytesCache.size > 1 &&
        (mediaBytesCache.size > MAX_CACHED_MEDIA_FILES || cachedTotalBytes > MAX_CACHED_MEDIA_BYTES)
      ) {
        const oldestKey = mediaBytesCache.keys().next().value!;
        if (oldestKey === absPath) break;
        const removed = mediaBytesCache.get(oldestKey);
        mediaBytesCache.delete(oldestKey);
        if (removed) cachedTotalBytes = Math.max(0, cachedTotalBytes - removed.approxBytes);
      }
      return loaded;
    }),
  };
  entry.promise.catch(() => {
    if (mediaBytesCache.get(absPath) === entry) {
      mediaBytesCache.delete(absPath);
    }
  });
  mediaBytesCache.set(absPath, entry);
  return entry.promise;
}

export function mediaBlobUrl(absPath: string): Promise<string> {
  let pending = mediaBlobCache.get(absPath);
  if (!pending) {
    pending = readMediaBytes(absPath).then(({ bytes, mime }) => {
      const url = URL.createObjectURL(new Blob([bytes as Uint8Array<ArrayBuffer>], { type: mime }));
      activeBlobUrls.add(url);
      return url;
    });
    pending.catch(() => {
      if (mediaBlobCache.get(absPath) === pending) mediaBlobCache.delete(absPath);
    });
    if (mediaBlobCache.size >= MAX_CACHED_MEDIA_FILES) {
      const oldest = mediaBlobCache.keys().next().value!;
      const evicted = mediaBlobCache.get(oldest);
      mediaBlobCache.delete(oldest);
      void evicted?.then((url) => {
        activeBlobUrls.delete(url);
        URL.revokeObjectURL(url);
      });
    }
    mediaBlobCache.set(absPath, pending);
  }
  return pending;
}
