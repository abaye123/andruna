// Pure functions for the pictures of a report (ADR 0261): what a picture
// may be, how it is named and how the issue shows it. No I/O here.

export const MAX_PICTURES = 4;
/** The app re-encodes to fit; KV itself takes values up to 25 MiB. */
export const MAX_PICTURE_BYTES = 1024 * 1024;
export const MAX_PICTURE_SIDE = 4096;
/** All pictures of one upload, with room for the multipart framing. */
export const MAX_UPLOAD_BYTES = MAX_PICTURES * MAX_PICTURE_BYTES + 16 * 1024;
/** Characters of an issue kept free for the pictures added after it was filed. */
export const PICTURES_ROOM = 1500;

const PICTURE_PATH = /^\/picture\/([0-9a-f]{32})\.(png|jpg)$/;
const TICKET = /^[0-9a-f]{32}$/;
const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
// Pixels and how to show them. Text, EXIF, time and animation chunks are
// refused: the app writes none, and they could carry personal data.
const PNG_CHUNKS = new Set(["IHDR", "PLTE", "IDAT", "IEND", "tRNS", "gAMA", "cHRM", "sRGB", "sBIT", "pHYs", "bKGD"]);

/** 128 random bits in hex: a ticket, or a picture's unguessable name. */
export function randomId() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}

export function isTicket(text) {
  return typeof text === "string" && TICKET.test(text);
}

/** The id and type in a picture's path, or null. */
export function parsePicturePath(path) {
  const m = PICTURE_PATH.exec(path);
  return m ? { id: m[1], type: m[2] } : null;
}

/** How many pictures a report announces: 0 when it says nothing (an older app), null when invalid. */
export function announcedPictures(input) {
  const n = input?.pictures;
  if (n === undefined || n === null) {
    return 0;
  }
  return Number.isInteger(n) && n >= 0 && n <= MAX_PICTURES ? n : null;
}

/**
 * Checks that `bytes` is one whole PNG or JPEG with nothing but the
 * picture in it. Returns `{ ok: true, type, width, height }` or
 * `{ ok: false, error }`.
 */
export function inspectPicture(bytes) {
  if (bytes.length > MAX_PICTURE_BYTES) {
    return { ok: false, error: "picture_too_large" };
  }
  const found = PNG_SIGNATURE.every((b, i) => bytes[i] === b)
    ? inspectPng(bytes)
    : bytes[0] === 0xff && bytes[1] === 0xd8
      ? inspectJpeg(bytes)
      : null;
  if (!found) {
    return { ok: false, error: "invalid_picture" };
  }
  if (found.width < 1 || found.height < 1 || found.width > MAX_PICTURE_SIDE || found.height > MAX_PICTURE_SIDE) {
    return { ok: false, error: "invalid_picture_size" };
  }
  return { ok: true, ...found };
}

function inspectPng(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let at = PNG_SIGNATURE.length;
  let size = null;
  let data = false;
  while (at + 12 <= bytes.length) {
    const length = view.getUint32(at);
    const name = String.fromCharCode(...bytes.subarray(at + 4, at + 8));
    const next = at + 12 + length;
    if (next > bytes.length || !PNG_CHUNKS.has(name) || (name === "IHDR") !== (size === null)) {
      return null;
    }
    if (name === "IHDR") {
      if (length !== 13) {
        return null;
      }
      size = { type: "png", width: view.getUint32(at + 8), height: view.getUint32(at + 12) };
    } else if (name === "IDAT") {
      data = true;
    } else if (name === "IEND") {
      // Nothing may follow the picture.
      return data && length === 0 && next === bytes.length ? size : null;
    }
    at = next;
  }
  return null;
}

function inspectJpeg(bytes) {
  let at = 2;
  let size = null;
  let scanned = false;
  while (at + 2 <= bytes.length) {
    if (bytes[at] !== 0xff) {
      return null;
    }
    const mark = bytes[at + 1];
    if (mark === 0xd9) {
      return scanned && at + 2 === bytes.length ? size : null;
    }
    const length = at + 4 <= bytes.length ? (bytes[at + 2] << 8) | bytes[at + 3] : 0;
    const next = at + 2 + length;
    if (length < 2 || next > bytes.length || !jpegSegmentAllowed(mark)) {
      return null;
    }
    if (mark >= 0xc0 && mark <= 0xcf && mark !== 0xc4) {
      if (size || length < 8) {
        return null;
      }
      size = { type: "jpg", width: (bytes[at + 7] << 8) | bytes[at + 8], height: (bytes[at + 5] << 8) | bytes[at + 6] };
    }
    at = next;
    if (mark === 0xda) {
      if (!size) {
        return null;
      }
      scanned = true;
      at = endOfScan(bytes, at);
    }
  }
  return null;
}

/**
 * Tables, frames, scans, and the two application segments that say how to
 * read the pixels (JFIF, Adobe). EXIF, XMP, ICC and comments are refused.
 */
function jpegSegmentAllowed(mark) {
  const frame = mark >= 0xc0 && mark <= 0xcf && mark !== 0xc8 && mark !== 0xcc;
  return frame || mark === 0xda || mark === 0xdb || mark === 0xdd || mark === 0xe0 || mark === 0xee;
}

/** Where the marker after the compressed data at `at` stands (stuffed bytes and restarts belong to the data). */
function endOfScan(bytes, at) {
  while (true) {
    at = bytes.indexOf(0xff, at);
    if (at < 0 || at + 1 >= bytes.length) {
      return bytes.length;
    }
    const next = bytes[at + 1];
    if (next !== 0x00 && !(next >= 0xd0 && next <= 0xd7)) {
      return at;
    }
    at += 2;
  }
}

/** The hidden line that says the pictures of this ticket are already in the text. */
export function picturesMarker(ids) {
  return `<!-- andruna-pictures:${ids[0]} -->`;
}

/** The part of the issue that shows the pictures. */
export function picturesText(origin, ids, types) {
  const images = types.map((type, i) => `![Picture ${i + 1}](${origin}/picture/${ids[i]}.${type})`);
  return ["", picturesMarker(ids), "### Pictures", "", images.join("\n\n"), ""].join("\n");
}
