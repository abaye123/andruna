// For the developer (ADR 0266): fetches the installation files of a report
// from the private bucket with wrangler and checks each against the list.
//
//   node tools/fetch-files.mjs <issue> [comment id] [folder]
//
// The comment id is the number at the end of a comment's address
// (#issuecomment-<id>); without it, the files of the issue itself. The
// folder is report-<issue> below the current one unless given. Needs
// `wrangler login` to the account that owns the bucket. WRANGLER is the
// command to run, `npx wrangler` unless set.

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, mkdirSync, readFileSync, renameSync, rmSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { pipeline } from "node:stream/promises";

const BUCKET = process.env.REPORT_FILES_BUCKET || "andruna-report-files";
const args = process.argv.slice(2);
const issue = args.shift();
const comment = /^\d+$/.test(args[0] ?? "") ? args.shift() : null;
if (!/^\d+$/.test(issue ?? "")) {
  console.error("usage: node tools/fetch-files.mjs <issue> [comment id] [folder]");
  process.exit(2);
}
const folder = resolve(args.shift() ?? `report-${issue}`);
mkdirSync(folder, { recursive: true });

function get(key, file) {
  const r = spawnSync(process.env.WRANGLER || "npx wrangler", ["r2", "object", "get", `${BUCKET}/${key}`, "--file", `"${file}"`, "--remote"], { shell: true, stdio: ["ignore", "ignore", "inherit"] });
  if (r.status !== 0) {
    throw new Error(`${key} is not in the bucket (files are deleted after 30 days), or wrangler failed`);
  }
}

const listFile = join(folder, "files.json");
get(`issue/${issue}/${comment ? `comment-${comment}` : "report"}.json`, listFile);
let failed = 0;
for (const f of JSON.parse(readFileSync(listFile, "utf8")).files) {
  // The names and keys become a path and a command here.
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]*\.apk$/.test(f.name) || !/^files\/[0-9a-f]{64}-[0-9a-f]{32}$/.test(f.key)) {
    throw new Error("the list is not one the worker wrote");
  }
  const file = join(folder, f.name);
  try {
    get(f.key, `${file}.part`);
    const hash = createHash("sha256");
    await pipeline(createReadStream(`${file}.part`), hash);
    if (statSync(`${file}.part`).size !== f.size || hash.digest("hex") !== f.sha256) {
      rmSync(`${file}.part`);
      throw new Error(`${f.name} is not the file the report names`);
    }
    renameSync(`${file}.part`, file);
    console.log(`${f.name}  ${f.size} bytes, SHA-256 as reported`);
  } catch (e) {
    failed++;
    console.error(e.message);
  }
}
console.log(failed ? `${failed} files are missing` : `All files are in ${folder}`);
process.exit(failed ? 1 : 0);
