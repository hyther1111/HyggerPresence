/**
 * Custom Tauri image protocol (`hygger-img`) URL helpers for zero-base64 local
 * cover, thumbnail, screenshot, and app icon rendering.
 *
 * On Windows WebView2, Tauri v2 serves custom URI schemes at:
 *   `http://<scheme>.localhost/...`
 * (and `<scheme>://localhost/...` on macOS/Linux).
 */

export const IMG_PROTOCOL_SCHEME = "hygger-img";

export function imgProtocolOrigin(): string {
  // Prefer Tauri v2's own runtime origin resolution (`http://<scheme>.localhost` on Windows WebView2)
  if (typeof window !== "undefined") {
    const internals = (
      window as unknown as {
        __TAURI_INTERNALS__?: { convertFileSrc?: (path: string, protocol?: string) => string };
      }
    ).__TAURI_INTERNALS__;
    if (typeof internals?.convertFileSrc === "function") {
      try {
        const probe = internals.convertFileSrc("", IMG_PROTOCOL_SCHEME);
        if (probe) {
          return probe.replace(/\/+$/, "");
        }
      } catch {
        // Fall through to platform default
      }
    }
  }
  const ua = typeof navigator !== "undefined" ? navigator.userAgent : "Windows";
  const isNonWindows =
    ua.includes("Macintosh") || (ua.includes("Linux") && !ua.includes("Windows"));
  return isNonWindows
    ? `${IMG_PROTOCOL_SCHEME}://localhost`
    : `http://${IMG_PROTOCOL_SCHEME}.localhost`;
}

// ---- RFC 1321 MD5 over UTF-8 bytes (matches Python hashlib.md5 & Rust md5::compute) ----

const MD5_S = [
  7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
  5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
  4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
  6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K = Array.from({ length: 64 }, (_, i) =>
  Math.floor(Math.abs(Math.sin(i + 1)) * 0x100000000) >>> 0,
);

export function md5Utf8(input: string): string {
  const bytes = new TextEncoder().encode(input);
  const bitLen = bytes.length * 8;
  const padLen = ((bytes.length + 8) >> 6) * 64 + 64;
  const buf = new Uint8Array(padLen);
  buf.set(bytes);
  buf[bytes.length] = 0x80;

  const view = new DataView(buf.buffer);
  view.setUint32(padLen - 8, bitLen >>> 0, true);
  view.setUint32(padLen - 4, Math.floor(bitLen / 0x100000000) >>> 0, true);

  let a0 = 0x67452301;
  let b0 = 0xefcdab89;
  let c0 = 0x98badcfe;
  let d0 = 0x10325476;

  const M = new Uint32Array(16);
  for (let offset = 0; offset < padLen; offset += 64) {
    for (let j = 0; j < 16; j++) {
      M[j] = view.getUint32(offset + j * 4, true);
    }
    let A = a0;
    let B = b0;
    let C = c0;
    let D = d0;

    for (let i = 0; i < 64; i++) {
      let F = 0;
      let g = 0;
      if (i < 16) {
        F = (B & C) | (~B & D);
        g = i;
      } else if (i < 32) {
        F = (D & B) | (~D & C);
        g = (5 * i + 1) % 16;
      } else if (i < 48) {
        F = B ^ C ^ D;
        g = (3 * i + 5) % 16;
      } else {
        F = C ^ (B | ~D);
        g = (7 * i) % 16;
      }
      const sum = (A + F + MD5_K[i] + M[g]) >>> 0;
      const s = MD5_S[i];
      const rot = ((sum << s) | (sum >>> (32 - s))) >>> 0;
      A = D;
      D = C;
      C = B;
      B = (B + rot) >>> 0;
    }

    a0 = (a0 + A) >>> 0;
    b0 = (b0 + B) >>> 0;
    c0 = (c0 + C) >>> 0;
    d0 = (d0 + D) >>> 0;
  }

  const out = new Uint8Array(16);
  const outView = new DataView(out.buffer);
  outView.setUint32(0, a0, true);
  outView.setUint32(4, b0, true);
  outView.setUint32(8, c0, true);
  outView.setUint32(12, d0, true);
  return Array.from(out, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** URL for the custom TitleBar app icon served straight from `icon.ico`. */
export function appIconUrl(): string {
  return `${imgProtocolOrigin()}/app-icon`;
}

let coverCacheRev = 1;

/** Bump the cover cache revision so any newly saved/updated local cover refreshes immediately. */
export function bustCoverCache(): number {
  coverCacheRev += 1;
  return coverCacheRev;
}

export function isRemoteImageUrl(value: string | undefined | null): boolean {
  return /^https?:\/\//i.test((value || "").trim());
}

/**
 * URL for a game cover image:
 * - Remote `http(s)://` URLs read `%APPDATA%\HyggerPresence\covers\cache\<md5>.img`
 *   directly from disk (downloading + caching on miss).
 * - Local image file paths (e.g. cropped covers in `covers/custom/`) stream via `/local-cover`
 *   with `Cache-Control: no-store` and a live cache-bust version parameter.
 */
export function coverImgUrl(urlOrPath: string): string {
  const trimmed = urlOrPath.trim();
  if (!trimmed) return "";
  if (isRemoteImageUrl(trimmed)) {
    const digest = md5Utf8(trimmed);
    return `${imgProtocolOrigin()}/cover/${digest}?url=${encodeURIComponent(trimmed)}`;
  }
  return `${imgProtocolOrigin()}/local-cover?path=${encodeURIComponent(trimmed)}&v=${coverCacheRev}`;
}

/** Direct local file URL for loading an arbitrary user-picked image into the crop modal. */
export function localImagePreviewUrl(filePath: string): string {
  const trimmed = filePath.trim();
  if (!trimmed) return "";
  if (isRemoteImageUrl(trimmed)) return coverImgUrl(trimmed);
  return `${imgProtocolOrigin()}/local-cover?path=${encodeURIComponent(trimmed)}&v=${Date.now()}`;
}

/** Direct URL for an already-cached cover by its 32-char MD5 hex digest. */
export function coverImgUrlByMd5(md5Hex: string): string {
  return `${imgProtocolOrigin()}/cover/${md5Hex.trim().toLowerCase()}`;
}

/**
 * URL for a cached screenshot thumbnail (`%LOCALAPPDATA%\HyggerPresence\thumbs\<md5>.png`).
 * If `srcPath` is supplied, the backend generates & caches the thumbnail on cache miss.
 */
export function thumbImgUrl(
  md5Hex: string,
  srcPath?: string,
  width = 320,
  height = 180,
): string {
  const base = `${imgProtocolOrigin()}/thumb/${md5Hex.trim().toLowerCase()}`;
  if (!srcPath) return base;
  return `${base}?path=${encodeURIComponent(srcPath)}&w=${width}&h=${height}`;
}

/** URL for a full-resolution local screenshot image streamed directly from disk. */
export function shotImgUrl(filePath: string): string {
  return `${imgProtocolOrigin()}/shot?path=${encodeURIComponent(filePath)}`;
}
