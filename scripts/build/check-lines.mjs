import { execFileSync } from "node:child_process";
import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = join(SCRIPT_DIR, "../..");
const LINES_EXEMPT_REL = "scripts/build/lines-exempt.json";

const RUST_MAX_LINES = 1500;
const UI_MAX_LINES = 1000;

const RUST_DIRS = ["core/src", "app/src", "server/src", "log/src", "zu/src"];
const UI_DIRS = ["ui/src"];
const UI_EXTS = [".ts", ".tsx"];

function walkFiles(root, relDir, exts, out) {
  const full = join(root, relDir);
  if (!statSync(full, { throwIfNoEntry: false })?.isDirectory()) return out;
  for (const name of readdirSync(full).sort()) {
    if (name === "node_modules" || name === "dist" || name === "target") continue;
    const rel = `${relDir}/${name}`;
    const st = statSync(join(root, rel));
    if (st.isDirectory()) walkFiles(root, rel, exts, out);
    else if (exts.some((ext) => name.endsWith(ext)) && !name.endsWith(".d.ts")) out.push(rel);
  }
  return out;
}

function countLines(text) {
  if (text.length === 0) return 0;
  let lines = 0;
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) lines++;
  }
  return text.charCodeAt(text.length - 1) === 10 ? lines : lines + 1;
}

function scanSourceLines(root) {
  const measured = new Map();
  for (const dir of RUST_DIRS) {
    for (const rel of walkFiles(root, dir, [".rs"], [])) {
      measured.set(rel, { lines: countLines(readFileSync(join(root, rel), "utf8")), cap: RUST_MAX_LINES });
    }
  }
  for (const dir of UI_DIRS) {
    for (const rel of walkFiles(root, dir, UI_EXTS, [])) {
      measured.set(rel, { lines: countLines(readFileSync(join(root, rel), "utf8")), cap: UI_MAX_LINES });
    }
  }
  return measured;
}

function readGitHeadJson(root, relPath) {
  for (const env of [process.env, { ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null" }]) {
    try {
      const raw = execFileSync("git", ["-C", root, "show", `HEAD:${relPath}`], {
        encoding: "utf8",
        env,
        stdio: ["ignore", "pipe", "ignore"],
      });
      return JSON.parse(raw);
    } catch {
      continue;
    }
  }
  return undefined;
}

/** Check or regenerate the file line-count ratchet across Rust and UI production sources. */
export function runLinesGate(root, writeBaseline = false) {
  const measured = scanSourceLines(root);
  const exemptPath = join(root, LINES_EXEMPT_REL);

  if (writeBaseline) {
    const rows = [...measured.entries()]
      .filter(([, info]) => info.lines > info.cap)
      .map(([file, info]) => ({ file, max: info.lines }))
      .sort((a, b) => (a.file < b.file ? -1 : a.file > b.file ? 1 : 0));
    mkdirSync(dirname(exemptPath), { recursive: true });
    writeFileSync(exemptPath, `${JSON.stringify(rows, null, 2)}\n`);
    console.log(
      `wrote ${LINES_EXEMPT_REL}: ${rows.length} files ratcheted (rust <= ${RUST_MAX_LINES}, ui <= ${UI_MAX_LINES})`,
    );
    return [];
  }

  const problems = [];
  if (!statSync(exemptPath, { throwIfNoEntry: false })?.isFile()) {
    return [`${LINES_EXEMPT_REL}: missing exempt list — Fix: run 'node scripts/build/check-lines.mjs --baseline'`];
  }

  const exempt = JSON.parse(readFileSync(exemptPath, "utf8"));
  if (!Array.isArray(exempt)) {
    return [`${LINES_EXEMPT_REL}: must be a JSON array of { file, max } entries`];
  }

  const allowed = new Map();
  for (const row of exempt) {
    if (!row || typeof row.file !== "string" || !Number.isInteger(row.max) || row.max <= 0) {
      problems.push(`${LINES_EXEMPT_REL}: invalid entry ${JSON.stringify(row)}`);
      continue;
    }
    if (allowed.has(row.file)) {
      problems.push(`${LINES_EXEMPT_REL}: duplicate entry for ${row.file}`);
      continue;
    }
    allowed.set(row.file, row.max);
  }

  for (const [file, max] of allowed) {
    const info = measured.get(file);
    if (!info) {
      problems.push(
        `${LINES_EXEMPT_REL}: ${file} is not a checked source file — Fix: remove ${file} from ${LINES_EXEMPT_REL}`,
      );
      continue;
    }
    if (max <= info.cap) {
      problems.push(
        `${LINES_EXEMPT_REL}: ${file} ceiling ${max} is at or below general cap ${info.cap} — Fix: remove ${file} from ${LINES_EXEMPT_REL}`,
      );
    }
    if (info.lines <= info.cap) {
      problems.push(
        `${file}:1: line-count exemption obsolete (${info.lines} lines <= cap ${info.cap}) — Fix: remove ${file} from ${LINES_EXEMPT_REL}`,
      );
    } else if (info.lines > max) {
      problems.push(
        `${file}:1: file line-count violation (${info.lines} lines > exempt ceiling ${max}, general cap ${info.cap}) — Fix: split cohesive modules or shrink ${file} to <= ${max} lines`,
      );
    }
  }

  for (const [file, info] of measured) {
    if (allowed.has(file)) continue;
    if (info.lines > info.cap) {
      problems.push(
        `${file}:1: file line-count violation (${info.lines} lines > cap ${info.cap}) — Fix: split ${file} into smaller modules (new files cannot be added to ${LINES_EXEMPT_REL})`,
      );
    }
  }

  const headRows = readGitHeadJson(root, LINES_EXEMPT_REL);
  if (Array.isArray(headRows)) {
    const headMap = new Map(headRows.map((r) => [r.file, r.max]));
    for (const [file, max] of allowed) {
      const prev = headMap.get(file);
      if (prev === undefined) {
        problems.push(
          `${LINES_EXEMPT_REL}: ${file} added to ratchet — Fix: split ${file} below its cap instead of adding exemptions`,
        );
      } else if (max > prev) {
        problems.push(
          `${LINES_EXEMPT_REL}: ${file} ceiling raised from ${prev} to ${max} — Fix: the file line-count ratchet only shrinks`,
        );
      }
    }
  }

  return problems;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const args = new Set(process.argv.slice(2));
  const writeBaseline = args.has("--baseline");
  if (args.size > (writeBaseline ? 1 : 0)) {
    console.error("Usage: node scripts/build/check-lines.mjs [--baseline]");
    process.exit(2);
  }
  const problems = runLinesGate(REPO_ROOT, writeBaseline);
  if (problems.length > 0) {
    for (const p of problems) console.error(p);
    process.exit(1);
  }
}
