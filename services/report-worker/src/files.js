// Pure functions for the installation files of a report (ADR 0266): what
// may be announced, where a file is kept and what the public issue says.
// No I/O here.

export const MIB = 1024 * 1024;
export const MAX_FILES = 60;
export const MAX_FILES_BYTES = 500 * MIB;
/** The smallest part R2 takes (but for a file's last one): the least to send again after a cut. */
export const PART_BYTES = 5 * MIB;
/** Files are deleted after this long: by the bucket's lifecycle rule, and by the worker's daily sweep. */
export const FILE_DAYS = 30;
/** A stored file is used again only while it has a week left for the developer to fetch it. */
export const REUSE_DAYS = 23;
/** How long an upload may take, with every interruption. */
export const FILES_TICKET_SECONDS = 24 * 3600;

const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,115}\.apk$/;
const SHA256 = /^[0-9a-f]{64}$/;
const MD5 = /^[0-9a-f]{32}$/;
const PART_PATH = /^\/files\/(\d{1,2})\/(\d{1,3})$/;

export function partCount(size) {
  return Math.ceil(size / PART_BYTES);
}

/** How many bytes part `n` (from 1) of a file of `size` bytes has; 0 when there is no such part. */
export function partSize(size, n) {
  const count = partCount(size);
  return n < 1 || n > count ? 0 : n < count ? PART_BYTES : size - PART_BYTES * (count - 1);
}

/** The file and part a path names, or null. */
export function parsePartPath(path) {
  const m = PART_PATH.exec(path);
  return m ? { index: Number(m[1]), part: Number(m[2]) } : null;
}

/**
 * The files a report announces: `[]` when it says nothing, null when the
 * list is malformed. Whether they are too large is for `tooLarge`: such a
 * report is filed all the same.
 */
export function announcedFiles(input) {
  const list = input?.installation_files;
  if (list === undefined || list === null) {
    return [];
  }
  if (!Array.isArray(list) || list.length > MAX_FILES || typeof input.package !== "string" || !input.package || input.kind === "suggestion") {
    return null;
  }
  const names = new Set();
  const files = [];
  for (const f of list) {
    if (
      f === null || typeof f !== "object" ||
      typeof f.name !== "string" || !NAME.test(f.name) || names.has(f.name) ||
      !Number.isSafeInteger(f.size) || f.size < 1 ||
      typeof f.sha256 !== "string" || !SHA256.test(f.sha256) ||
      typeof f.md5 !== "string" || !MD5.test(f.md5)
    ) {
      return null;
    }
    names.add(f.name);
    files.push({ name: f.name, size: f.size, sha256: f.sha256, md5: f.md5 });
  }
  return files;
}

export function tooLarge(files) {
  return files.reduce((sum, f) => sum + f.size, 0) > MAX_FILES_BYTES;
}

/**
 * Where a file of an upload is kept: under the upload's own random name, so
 * that nothing one upload does can touch what another one stored.
 */
export function fileKey(mark, index) {
  return `files/${mark}/${index}`;
}

/**
 * What a stored file is found by when it is announced again. The worker
 * cannot afford to compute the SHA-256 of a large file, so it only has the
 * sender's word for it; what it does check is the size and the MD5 of the
 * part MD5s, which R2 computes from what arrived. All are in the name, so a
 * file with a false SHA-256 is never taken for the real one.
 */
export function contentName(file) {
  return `${file.sha256}-${file.md5}-${file.size}`;
}

/** How many parts an upload may send in all: each one several times, for bad connections, and not for ever. */
export function maxPuts(files) {
  return 40 + 4 * files.reduce((sum, f) => sum + partCount(f.size), 0);
}

/** What R2 calls the content of a file put together from parts. */
export function fileEtag(file) {
  return `${file.md5}-${partCount(file.size)}`;
}

/** The list for the developer: which stored object is which file of the report. */
export function manifestKey(issue, target) {
  const comment = /^\/issues\/comments\/(\d+)$/.exec(target);
  return `issue/${issue}/${comment ? `comment-${comment[1]}` : "report"}.json`;
}

export function sizeText(bytes) {
  return bytes < MIB / 10 ? `${Math.max(1, Math.round(bytes / 1024))} KB` : `${(bytes / MIB).toFixed(1)} MB`;
}

/** The hidden line that says these files are already in the text (its random id is not the ticket, which stays secret). */
export function filesMarker(mark) {
  return `<!-- andruna-files:${mark} -->`;
}

/** The part of the public issue about the files: names, sizes and hashes, and no way to get them. */
export function filesText(mark, files) {
  return [
    "",
    filesMarker(mark),
    "### Installation files",
    "",
    `The app's installation files were attached for the developer. They are not public and are deleted after ${FILE_DAYS} days.`,
    "",
    "| File | Size | SHA-256 |",
    "| --- | --- | --- |",
    ...files.map((f) => `| \`${f.name}\` | ${sizeText(f.size)} | \`${f.sha256}\` |`),
    "",
  ].join("\n");
}

/** Characters of an issue kept free for `filesText`. */
export function filesRoom(files) {
  return files.length === 0 ? 0 : 400 + files.reduce((sum, f) => sum + f.name.length + 100, 0);
}
