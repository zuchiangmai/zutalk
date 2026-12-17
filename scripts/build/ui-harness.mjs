import { execFileSync } from "node:child_process";
import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, posix } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = join(SCRIPT_DIR, "../..");
const COMMENTS_EXEMPT_REL = "scripts/build/comments-exempt.json";
const GARDEN_EXEMPT_REL = "scripts/build/garden-exempt.json";
const UI_EXTS = [".ts", ".tsx"];

let cachedParseAst;
const parsedAstCache = new Map();
const repoTextCache = new Map();
const dirFilesCache = new Map();

async function loadParseAst() {
  if (cachedParseAst) return cachedParseAst;
  const req = createRequire(join(REPO_ROOT, "ui/package.json"));
  const viteEntry = req.resolve("vite");
  const mod = await import(pathToFileURL(viteEntry).href);
  cachedParseAst = mod.parseAst;
  return cachedParseAst;
}

function readRepoText(root, rel) {
  const full = join(root, rel);
  let text = repoTextCache.get(full);
  if (text === undefined) {
    text = readFileSync(full, "utf8");
    repoTextCache.set(full, text);
  }
  return text;
}

async function parseCachedTsModule(text, relFile) {
  const parseAst = await loadParseAst();
  const lang = relFile.endsWith(".tsx") ? "tsx" : "ts";
  const key = `${lang}\0${text}`;
  let entry = parsedAstCache.get(key);
  if (!entry) {
    entry = { ast: parseAst(text, { lang }), starts: undefined };
    parsedAstCache.set(key, entry);
  }
  return entry;
}

function lineStartsFor(entry, text) {
  if (!entry.starts) entry.starts = buildLineStarts(text);
  return entry.starts;
}

function toPosix(p) {
  return p.replace(/\\/g, "/");
}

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

function collectFiles(root, relDir, exts) {
  const key = `${root}\0${relDir}\0${exts.join("\0")}`;
  let files = dirFilesCache.get(key);
  if (!files) {
    files = walkFiles(root, relDir, exts, []);
    dirFilesCache.set(key, files);
  }
  return [...files];
}

function buildLineStarts(text) {
  const starts = [0];
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) starts.push(i + 1);
  }
  return starts;
}

function offsetToLine(starts, offset) {
  let lo = 0;
  let hi = starts.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (starts[mid] <= offset) lo = mid + 1;
    else hi = mid - 1;
  }
  return hi + 1;
}

function unwrapExpr(node) {
  let cur = node;
  while (
    cur &&
    typeof cur === "object" &&
    (cur.type === "TSAsExpression" ||
      cur.type === "TSSatisfiesExpression" ||
      cur.type === "TSNonNullExpression" ||
      cur.type === "TSTypeAssertion" ||
      cur.type === "ParenthesizedExpression" ||
      cur.type === "ChainExpression")
  ) {
    cur = cur.expression;
  }
  return cur;
}

function walkAst(root, visit) {
  const stack = [root];
  while (stack.length > 0) {
    const cur = stack.pop();
    if (!cur || typeof cur !== "object") continue;
    if (Array.isArray(cur)) {
      for (let i = cur.length - 1; i >= 0; i--) stack.push(cur[i]);
      continue;
    }
    if (typeof cur.type === "string") visit(cur);
    for (const k of Object.keys(cur)) {
      if (k === "type" || k === "start" || k === "end" || k === "loc" || k === "range") continue;
      const v = cur[k];
      if (v && typeof v === "object") stack.push(v);
    }
  }
}

function propName(prop) {
  if (!prop || typeof prop !== "object") return undefined;
  if (prop.type === "Identifier") return prop.name;
  if (prop.type === "Literal" && typeof prop.value === "string") return prop.value;
  return undefined;
}

function isAllowedTauriBus(relFile) {
  return relFile.startsWith("ui/src/bus/");
}

/** Check a single UI TypeScript/TSX module via Vite OXC `parseAst` and return educator diagnostics. */
export async function checkUiSource(text, relFile) {
  const parsed = await parseCachedTsModule(text, relFile);
  const { ast } = parsed;
  const starts = lineStartsFor(parsed, text);
  const problems = [];
  const inBus = isAllowedTauriBus(relFile);

  const bannedCallAliases = new Map();
  const bannedNewAliases = new Map();
  const reactNamespaces = new Set(["React"]);
  const tauriCoreNamespaces = new Set();

  for (const stmt of ast.body ?? []) {
    if (stmt?.type !== "ImportDeclaration") continue;
    const src = typeof stmt.source?.value === "string" ? stmt.source.value : "";
    const line = offsetToLine(starts, stmt.start ?? 0);
    if (!inBus && (src === "@tauri-apps/api" || src.startsWith("@tauri-apps/api/") || src.startsWith("@tauri-apps/plugin-dialog"))) {
      problems.push(
        `${relFile}:${line}: forbidden IPC import "${src}" outside ui/src/bus/ — Fix: move Tauri invoke/Channel/dialog calls into ui/src/bus/ and expose typed dsh hooks or actions`,
      );
    }
    for (const sp of stmt.specifiers ?? []) {
      if (stmt.importKind === "type" || sp.importKind === "type") continue;
      const local = sp.local?.name;
      if (!local) continue;
      if (sp.type === "ImportNamespaceSpecifier" || sp.type === "ImportDefaultSpecifier") {
        if (src === "react") reactNamespaces.add(local);
        if (src.startsWith("@tauri-apps/api")) tauriCoreNamespaces.add(local);
      } else if (sp.type === "ImportSpecifier") {
        const imported = propName(sp.imported);
        if (!inBus && src === "react" && imported === "useSyncExternalStore") {
          problems.push(
            `${relFile}:${line}: useSyncExternalStore imported outside ui/src/bus/ — Fix: subscribe to external stores inside ui/src/bus/source.ts and pass snapshots/hooks to components`,
          );
          bannedCallAliases.set(local, "useSyncExternalStore");
        }
        if (!inBus && imported === "invoke") bannedCallAliases.set(local, "invoke");
        if (!inBus && imported === "Channel") bannedNewAliases.set(local, "Channel");
      }
    }
  }

  walkAst(ast, (node) => {
    const line = offsetToLine(starts, node.start ?? 0);
    if (node.type === "CallExpression") {
      const callee = unwrapExpr(node.callee);
      if (!inBus && callee?.type === "Identifier") {
        const hit = bannedCallAliases.get(callee.name) ?? (callee.name === "invoke" || callee.name === "useSyncExternalStore" ? callee.name : undefined);
        if (hit) {
          problems.push(
            `${relFile}:${line}: ${hit}() called outside ui/src/bus/ — Fix: encapsulate IPC and store subscriptions inside ui/src/bus/`,
          );
        }
      } else if (callee?.type === "MemberExpression") {
        const obj = unwrapExpr(callee.object);
        const prop = propName(callee.property);
        if (
          prop === "log" &&
          ((obj?.type === "Identifier" && obj.name === "console") ||
            (obj?.type === "MemberExpression" && propName(obj.property) === "console"))
        ) {
          problems.push(
            `${relFile}:${line}: console.log is forbidden in ui/src — Fix: remove debug logging and surface state via structured bus signals or core events`,
          );
        }
        if (!inBus && prop === "useSyncExternalStore" && obj?.type === "Identifier" && reactNamespaces.has(obj.name)) {
          problems.push(
            `${relFile}:${line}: React.useSyncExternalStore called outside ui/src/bus/ — Fix: move external store binding into ui/src/bus/`,
          );
        }
        if (!inBus && prop === "invoke" && obj?.type === "Identifier" && tauriCoreNamespaces.has(obj.name)) {
          problems.push(
            `${relFile}:${line}: Tauri invoke() called outside ui/src/bus/ — Fix: route IPC commands through ui/src/bus/`,
          );
        }
      }
    } else if (!inBus && node.type === "NewExpression") {
      const callee = unwrapExpr(node.callee);
      if (callee?.type === "Identifier" && (callee.name === "Channel" || bannedNewAliases.has(callee.name))) {
        problems.push(
          `${relFile}:${line}: new Channel() constructed outside ui/src/bus/ — Fix: subscribe to 10 Hz Tauri channels only in ui/src/bus/index.ts`,
        );
      } else if (
        callee?.type === "MemberExpression" &&
        propName(callee.property) === "Channel" &&
        unwrapExpr(callee.object)?.type === "Identifier" &&
        tauriCoreNamespaces.has(unwrapExpr(callee.object).name)
      ) {
        problems.push(
          `${relFile}:${line}: new Channel() constructed outside ui/src/bus/ — Fix: subscribe to 10 Hz Tauri channels only in ui/src/bus/index.ts`,
        );
      }
    } else if (node.type === "JSXAttribute" && node.name?.type === "JSXIdentifier" && node.name.name === "dangerouslySetInnerHTML") {
      problems.push(
        `${relFile}:${line}: dangerouslySetInnerHTML is forbidden in ui/src — Fix: render structured React elements instead of raw HTML strings`,
      );
    } else if (node.type === "Property" && propName(node.key) === "dangerouslySetInnerHTML") {
      problems.push(
        `${relFile}:${line}: dangerouslySetInnerHTML property is forbidden in ui/src — Fix: render structured React elements instead of raw HTML strings`,
      );
    }
  });

  return problems;
}

async function runUiGate(root) {
  const problems = [];
  for (const rel of collectFiles(root, "ui/src", UI_EXTS)) {
    const text = readRepoText(root, rel);
    problems.push(...(await checkUiSource(text, rel)));
  }

  for (const dir of ["ui/src", "ui/tests", "ui/dev"]) {
    for (const rel of collectFiles(root, dir, [".svelte", ".svelte.ts"])) {
      problems.push(`${rel}:1: Svelte remnant file is forbidden — Fix: delete ${rel} and implement components in React 19 TSX`);
    }
  }

  const pkgPath = join(root, "ui/package.json");
  if (statSync(pkgPath, { throwIfNoEntry: false })?.isFile()) {
    const pkg = JSON.parse(readRepoText(root, "ui/package.json"));
    for (const bag of [pkg.dependencies ?? {}, pkg.devDependencies ?? {}]) {
      for (const banned of ["svelte", "svelte-check", "@sveltejs/vite-plugin-svelte"]) {
        if (banned in bag) {
          problems.push(`ui/package.json:1: forbidden dependency "${banned}" — Fix: remove Svelte packages from ui/package.json`);
        }
      }
    }
  }

  for (const rel of collectFiles(root, "ui/src", [".css"])) {
    const lines = readRepoText(root, rel).split("\n");
    for (let i = 0; i < lines.length; i++) {
      if (/@import\s+(?:url\s*\(\s*)?["']?https?:\/\//.test(lines[i])) {
        problems.push(
          `${rel}:${i + 1}: external CSS @import URL is forbidden — Fix: bundle fonts and stylesheets locally so desktop startup stays 100% offline-safe`,
        );
      }
    }
  }

  return problems;
}

function collectExportedDocTargetStarts(ast) {
  const targets = new Set();
  walkAst(ast, (node) => {
    if (node.type === "ExportNamedDeclaration" || node.type === "ExportDefaultDeclaration" || node.type === "ExportAllDeclaration") {
      if (typeof node.start === "number") targets.add(node.start);
      const decl = node.declaration;
      if (decl && typeof decl === "object") {
        if (typeof decl.start === "number") targets.add(decl.start);
        if (decl.type === "TSInterfaceDeclaration" && Array.isArray(decl.body?.body)) {
          for (const m of decl.body.body) if (typeof m?.start === "number") targets.add(m.start);
        } else if (decl.type === "ClassDeclaration" && Array.isArray(decl.body?.body)) {
          for (const m of decl.body.body) if (typeof m?.start === "number") targets.add(m.start);
        }
      }
    }
  });
  return targets;
}

function isOnlyWhitespaceBetween(text, end, nextStart) {
  for (let i = end; i < nextStart; i++) {
    const ch = text.charCodeAt(i);
    if (ch !== 32 && ch !== 9 && ch !== 10 && ch !== 13) return false;
  }
  return true;
}

function isAllowedTsDirective(comment, value) {
  const trimmed = value.trim();
  if (comment.type === "Line") {
    if (/^\/\s*<reference\b/.test(trimmed)) return true;
    if (/^@(?:ts-expect-error|ts-check|ts-nocheck|jsx|jsxImportSource)\b/.test(trimmed)) return true;
    if (/^(?:biome-ignore|biome-ignore-all|eslint-disable|v8 ignore|c8 ignore)\b/.test(trimmed)) return true;
    if (/^dropped:\s*\S/.test(trimmed)) return true;
    return false;
  }
  return /^[@#]__(?:PURE|NO_SIDE_EFFECTS)__$/.test(trimmed) || /^(?:biome-ignore|v8 ignore|c8 ignore)\b/.test(trimmed);
}

function collectNonCommentAstRanges(ast) {
  const ranges = [];
  walkAst(ast, (node) => {
    if (
      (node.type === "Literal" || node.type === "TemplateElement" || node.type === "JSXText") &&
      typeof node.start === "number" &&
      typeof node.end === "number" &&
      node.end > node.start
    ) {
      ranges.push([node.start, node.end]);
    }
  });
  ranges.sort((a, b) => a[0] - b[0]);
  return ranges;
}

function insideRanges(ranges, pos) {
  let lo = 0;
  let hi = ranges.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const [start, end] = ranges[mid];
    if (pos < start) hi = mid - 1;
    else if (pos >= end) lo = mid + 1;
    else return end;
  }
  return -1;
}

function extractTsCommentsWithAst(text, ast) {
  const skipRanges = collectNonCommentAstRanges(ast);
  const comments = [];
  const len = text.length;
  let i = 0;
  if (text.startsWith("#!")) {
    while (i < len && text.charCodeAt(i) !== 10) i++;
  }
  while (i < len) {
    const skipEnd = insideRanges(skipRanges, i);
    if (skipEnd !== -1) {
      i = skipEnd;
      continue;
    }
    const ch = text[i];
    const next = text[i + 1];
    if (ch === "/" && next === "/") {
      const start = i;
      let end = i + 2;
      while (end < len && text.charCodeAt(end) !== 10) end++;
      comments.push({ type: "Line", start, end, value: text.slice(i + 2, end) });
      i = end;
      continue;
    }
    if (ch === "/" && next === "*") {
      const start = i;
      let end = i + 2;
      while (end + 1 < len && !(text[end] === "*" && text[end + 1] === "/")) end++;
      const closeEnd = end + 1 < len ? end + 2 : len;
      comments.push({ type: "Block", start, end: closeEnd, value: text.slice(i + 2, end) });
      i = closeEnd;
      continue;
    }
    i++;
  }
  return comments;
}

/** Count disallowed implementation comments in a TypeScript/TSX module using OXC `parseAst`. */
export async function countDisallowedTsComments(text, relFile) {
  const parsed = await parseCachedTsModule(text, relFile);
  const { ast } = parsed;
  const starts = lineStartsFor(parsed, text);
  const exportStarts = [...collectExportedDocTargetStarts(ast)].sort((a, b) => a - b);
  const violations = [];

  for (const c of extractTsCommentsWithAst(text, ast)) {
    const val = String(c.value ?? "");
    if (isAllowedTsDirective(c, val)) continue;
    if (c.type === "Block" && val.startsWith("*") && !val.startsWith("**")) {
      const end = c.end ?? 0;
      const attachTarget = exportStarts.find((s) => s >= end && isOnlyWhitespaceBetween(text, end, s));
      if (attachTarget !== undefined) continue;
    }
    const line = offsetToLine(starts, c.start ?? 0);
    const kind = c.type === "Line" ? "//" : val.startsWith("*") ? "/** (non-exported)" : "/* */";
    violations.push({ line, kind });
  }
  return violations;
}

/** Scan a Rust source file lexically and return disallowed non-doc implementation comments. */
export function countDisallowedRustComments(text) {
  const starts = buildLineStarts(text);
  const violations = [];
  const len = text.length;
  let i = 0;
  if (text.startsWith("#!")) {
    while (i < len && text.charCodeAt(i) !== 10) i++;
  }

  while (i < len) {
    const ch = text[i];
    const next = text[i + 1];

    if (ch === "r" || (ch === "b" && next === "r")) {
      let p = ch === "b" ? i + 2 : i + 1;
      let hashes = 0;
      while (p < len && text[p] === "#") {
        hashes++;
        p++;
      }
      if (p < len && text[p] === '"') {
        p++;
        while (p < len) {
          if (text[p] === '"') {
            let closeHashes = 0;
            let q = p + 1;
            while (q < len && closeHashes < hashes && text[q] === "#") {
              closeHashes++;
              q++;
            }
            if (closeHashes === hashes) {
              i = q;
              break;
            }
          }
          p++;
        }
        if (p >= len) break;
        continue;
      }
    }

    if (ch === '"' || (ch === "b" && next === '"')) {
      i += ch === "b" ? 2 : 1;
      while (i < len) {
        if (text[i] === "\\") i += 2;
        else if (text[i] === '"') {
          i++;
          break;
        } else i++;
      }
      continue;
    }

    if (ch === "'") {
      if (i + 2 < len && text[i + 1] === "\\") {
        let q = i + 2;
        while (q < len && q < i + 12 && text[q] !== "'" && text[q] !== "\n") q++;
        if (q < len && text[q] === "'") {
          i = q + 1;
          continue;
        }
      } else if (i + 2 < len && text[i + 2] === "'") {
        i += 3;
        continue;
      }
    }

    if (ch === "/" && next === "/") {
      const start = i;
      let end = i + 2;
      while (end < len && text.charCodeAt(end) !== 10) end++;
      const third = text[i + 2];
      const fourth = text[i + 3];
      const isOuterDoc = third === "/" && fourth !== "/";
      const isInnerDoc = third === "!";
      if (!isOuterDoc && !isInnerDoc) {
        const body = text.slice(i + 2, end).trim();
        const allowedDirective = /^dropped:\s*\S/.test(body) || /^before the log:\s*\S/.test(body);
        if (!allowedDirective) {
          violations.push({ line: offsetToLine(starts, start), kind: "//" });
        }
      }
      i = end;
      continue;
    }

    if (ch === "/" && next === "*") {
      const start = i;
      const third = text[i + 2];
      const fourth = text[i + 3];
      const isBlockDoc = (third === "*" && fourth !== "*" && fourth !== "/") || third === "!";
      let depth = 1;
      i += 2;
      while (i < len && depth > 0) {
        if (text[i] === "/" && text[i + 1] === "*") {
          depth++;
          i += 2;
        } else if (text[i] === "*" && text[i + 1] === "/") {
          depth--;
          i += 2;
        } else {
          i++;
        }
      }
      if (!isBlockDoc) {
        violations.push({ line: offsetToLine(starts, start), kind: "/* */" });
      }
      continue;
    }

    i++;
  }

  return violations;
}

async function scanAllComments(root) {
  const counts = new Map();
  const rustDirs = ["core/src", "core/tests", "app/src", "app/tests", "server/src", "server/tests", "log/src", "zu/src", "zu/tests"];
  for (const dir of rustDirs) {
    for (const rel of collectFiles(root, dir, [".rs"])) {
      const hits = countDisallowedRustComments(readRepoText(root, rel));
      if (hits.length > 0) counts.set(rel, hits);
    }
  }
  for (const dir of ["ui/src", "ui/tests", "ui/dev"]) {
    for (const rel of collectFiles(root, dir, UI_EXTS)) {
      const hits = await countDisallowedTsComments(readRepoText(root, rel), rel);
      if (hits.length > 0) counts.set(rel, hits);
    }
  }
  return counts;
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

async function runCommentsGate(root, writeBaseline) {
  const counts = await scanAllComments(root);
  const exemptPath = join(root, COMMENTS_EXEMPT_REL);
  if (writeBaseline) {
    const rows = [...counts.entries()]
      .map(([file, hits]) => ({ file, max: hits.length }))
      .sort((a, b) => (a.file < b.file ? -1 : a.file > b.file ? 1 : 0));
    mkdirSync(dirname(exemptPath), { recursive: true });
    writeFileSync(exemptPath, `${JSON.stringify(rows, null, 2)}\n`);
    const total = rows.reduce((s, r) => s + r.max, 0);
    console.log(`wrote ${COMMENTS_EXEMPT_REL}: ${rows.length} files, ${total} legacy comments ratcheted`);
    return [];
  }

  const problems = [];
  const exempt = JSON.parse(readFileSync(exemptPath, "utf8"));
  const allowed = new Map();
  for (const row of exempt) {
    if (allowed.has(row.file)) problems.push(`${COMMENTS_EXEMPT_REL}: duplicate entry for ${row.file}`);
    allowed.set(row.file, row.max);
  }

  for (const [file, hits] of counts) {
    const max = allowed.get(file) ?? 0;
    if (hits.length > max) {
      const preview = hits
        .slice(0, 4)
        .map((h) => `L${h.line}(${h.kind})`)
        .join(", ");
      problems.push(
        `${file}:${hits[0].line}: zero-comments violation (${hits.length} disallowed comment(s) > ceiling ${max}: ${preview}) — Fix: remove inline // or block comments; encode invariants in types/names, or use /// / /** */ doc-comments on public items`,
      );
    }
  }

  const headRows = readGitHeadJson(root, COMMENTS_EXEMPT_REL);
  if (Array.isArray(headRows)) {
    const headMap = new Map(headRows.map((r) => [r.file, r.max]));
    for (const [file, max] of allowed) {
      const prev = headMap.get(file);
      if (prev === undefined) {
        problems.push(
          `${COMMENTS_EXEMPT_REL}: ${file} added to ratchet — Fix: delete inline comments in ${file} instead of adding exemptions`,
        );
      } else if (max > prev) {
        problems.push(
          `${COMMENTS_EXEMPT_REL}: ${file} ceiling raised from ${prev} to ${max} — Fix: the comment ratchet only shrinks`,
        );
      }
    }
  }

  return problems;
}

function resolveUiRelative(fromFile, spec, known) {
  const clean = spec.split("?")[0]?.split("#")[0] ?? "";
  if (!clean.startsWith(".")) return undefined;
  const base = toPosix(posix.normalize(posix.join(posix.dirname(fromFile), clean)));
  if (known.has(base)) return base;
  const stripped = base.replace(/\.(js|jsx)$/, "");
  for (const candidate of [stripped, base]) {
    for (const ext of UI_EXTS) {
      if (known.has(`${candidate}${ext}`)) return `${candidate}${ext}`;
    }
    for (const ext of UI_EXTS) {
      if (known.has(`${candidate}/index${ext}`)) return `${candidate}/index${ext}`;
    }
  }
  return undefined;
}

function boundPatternNames(pat, out) {
  if (!pat || typeof pat !== "object") return;
  if (pat.type === "Identifier" && typeof pat.name === "string") out.push(pat.name);
  else if (pat.type === "AssignmentPattern") boundPatternNames(pat.left, out);
  else if (pat.type === "RestElement") boundPatternNames(pat.argument, out);
  else if (pat.type === "ArrayPattern") {
    for (const el of pat.elements ?? []) boundPatternNames(el, out);
  } else if (pat.type === "ObjectPattern") {
    for (const p of pat.properties ?? []) boundPatternNames(p?.type === "RestElement" ? p.argument : p?.value, out);
  }
}

async function analyzeUiModule(text, relFile) {
  const { ast } = await parseCachedTsModule(text, relFile);
  const declaredExports = [];
  const edges = new Map();
  const recordEdge = (spec, all, names = []) => {
    let e = edges.get(spec);
    if (!e) {
      e = { all: false, names: new Set() };
      edges.set(spec, e);
    }
    if (all) e.all = true;
    for (const n of names) e.names.add(n);
  };

  for (const stmt of ast.body ?? []) {
    if (!stmt) continue;
    if (stmt.type === "ImportDeclaration") {
      const spec = typeof stmt.source?.value === "string" ? stmt.source.value : undefined;
      if (!spec) continue;
      let ns = false;
      const names = [];
      for (const sp of stmt.specifiers ?? []) {
        if (sp.type === "ImportNamespaceSpecifier") ns = true;
        else if (sp.type === "ImportDefaultSpecifier") names.push("default");
        else if (sp.type === "ImportSpecifier") {
          const n = propName(sp.imported);
          if (n) names.push(n);
        }
      }
      recordEdge(spec, ns, names);
    } else if (stmt.type === "ExportDefaultDeclaration") {
      declaredExports.push("default");
    } else if (stmt.type === "ExportAllDeclaration") {
      const spec = typeof stmt.source?.value === "string" ? stmt.source.value : undefined;
      if (spec) recordEdge(spec, true);
      const exp = propName(stmt.exported);
      if (exp) declaredExports.push(exp);
    } else if (stmt.type === "ExportNamedDeclaration") {
      const src = typeof stmt.source?.value === "string" ? stmt.source.value : undefined;
      const decl = stmt.declaration;
      if (decl) {
        if (decl.id?.name) declaredExports.push(decl.id.name);
        else if (decl.type === "VariableDeclaration") {
          for (const d of decl.declarations ?? []) boundPatternNames(d.id, declaredExports);
        }
      }
      const reexp = [];
      for (const sp of stmt.specifiers ?? []) {
        const exp = propName(sp.exported);
        if (exp) declaredExports.push(exp);
        if (src) {
          const loc = propName(sp.local);
          if (loc) reexp.push(loc);
        }
      }
      if (src) recordEdge(src, false, reexp);
    }
  }

  walkAst(ast, (node) => {
    if (node.type === "ImportExpression" && typeof node.source?.value === "string") {
      recordEdge(node.source.value, true);
    }
  });

  return { declaredExports: [...new Set(declaredExports)], edges };
}

async function runGardenGate(root, writeBaseline) {
  const uiSrc = collectFiles(root, "ui/src", UI_EXTS);
  const uiSeeds = ["ui/src/main.tsx", ...collectFiles(root, "ui/dev", UI_EXTS), ...collectFiles(root, "ui/tests", UI_EXTS)];
  const allKnown = new Set([...uiSrc, ...uiSeeds]);
  const analyzed = new Map();
  for (const file of allKnown) {
    if (!statSync(join(root, file), { throwIfNoEntry: false })?.isFile()) continue;
    analyzed.set(file, await analyzeUiModule(readRepoText(root, file), file));
  }

  const adj = new Map();
  const usedSymbols = new Map();
  const starTargets = new Set();
  for (const [fromFile, info] of analyzed) {
    for (const [spec, edge] of info.edges) {
      const target = resolveUiRelative(fromFile, spec, allKnown);
      if (!target) continue;
      if (!adj.has(fromFile)) adj.set(fromFile, new Set());
      adj.get(fromFile).add(target);
      if (edge.all) starTargets.add(target);
      else {
        if (!usedSymbols.has(target)) usedSymbols.set(target, new Set());
        for (const n of edge.names) usedSymbols.get(target).add(n);
      }
    }
  }

  const reachable = new Set();
  const queue = uiSeeds.filter((f) => analyzed.has(f));
  for (const s of queue) reachable.add(s);
  while (queue.length > 0) {
    const cur = queue.pop();
    for (const next of adj.get(cur) ?? []) {
      if (!reachable.has(next)) {
        reachable.add(next);
        queue.push(next);
      }
    }
  }

  const orphanFiles = uiSrc.filter((f) => !reachable.has(f)).sort();
  const unusedByFile = new Map();
  for (const file of uiSrc) {
    if (file === "ui/src/main.tsx" || orphanFiles.includes(file) || starTargets.has(file)) continue;
    const info = analyzed.get(file);
    if (!info || info.declaredExports.length === 0) continue;
    const used = usedSymbols.get(file) ?? new Set();
    const dead = info.declaredExports.filter((s) => !used.has(s)).sort();
    if (dead.length > 0) unusedByFile.set(file, dead);
  }

  const exemptPath = join(root, GARDEN_EXEMPT_REL);
  if (writeBaseline) {
    const rows = [
      ...orphanFiles.map((file) => ({ file, rule: "orphan-file" })),
      ...[...unusedByFile.entries()].map(([file, symbols]) => ({ file, rule: "unused-export", symbols })),
    ].sort((a, b) => (a.rule !== b.rule ? (a.rule < b.rule ? -1 : 1) : a.file < b.file ? -1 : 1));
    mkdirSync(dirname(exemptPath), { recursive: true });
    writeFileSync(exemptPath, `${JSON.stringify(rows, null, 2)}\n`);
    console.log(`wrote ${GARDEN_EXEMPT_REL}: ${rows.length} entries`);
    return [];
  }

  const problems = [];
  const exempt = JSON.parse(readFileSync(exemptPath, "utf8"));
  const exemptOrphans = new Set(exempt.filter((e) => e.rule === "orphan-file").map((e) => e.file));
  const exemptExports = new Map(exempt.filter((e) => e.rule === "unused-export").map((e) => [e.file, new Set(e.symbols ?? [])]));

  for (const file of orphanFiles) {
    if (!exemptOrphans.has(file)) {
      problems.push(
        `${file}:1: orphan-file: UI module is unreachable from main.tsx, dev/, and tests/ — Fix: delete ${file} or wire it into the UI tree`,
      );
    }
  }
  for (const [file, syms] of unusedByFile) {
    const allow = exemptExports.get(file);
    const newlyDead = allow ? syms.filter((s) => !allow.has(s)) : syms;
    if (newlyDead.length > 0) {
      problems.push(
        `${file}:1: unused-export [${newlyDead.join(", ")}] imported nowhere in ui/ — Fix: drop 'export' or delete the dead symbol(s)`,
      );
    }
  }

  for (const dir of ["core/src", "app/src", "server/src", "log/src", "zu/src"]) {
    for (const rel of collectFiles(root, dir, [".rs"])) {
      const lines = readRepoText(root, rel).split("\n");
      for (let i = 0; i < lines.length; i++) {
        if (/^\s*#!\[allow\([^)]*(?:dead_code|unused_imports)|^\s*#\[allow\([^)]*(?:dead_code|unused_imports)/.test(lines[i])) {
          problems.push(
            `${rel}:${i + 1}: suppressing dead_code or unused_imports is forbidden — Fix: delete the unused Rust item/import instead of silencing the compiler`,
          );
        }
      }
    }
  }

  const headRows = readGitHeadJson(root, GARDEN_EXEMPT_REL);
  if (Array.isArray(headRows)) {
    const prevOrphans = new Set(headRows.filter((e) => e.rule === "orphan-file").map((e) => e.file));
    const prevExports = new Map(headRows.filter((e) => e.rule === "unused-export").map((e) => [e.file, new Set(e.symbols ?? [])]));
    for (const f of exemptOrphans) {
      if (!prevOrphans.has(f)) problems.push(`${GARDEN_EXEMPT_REL}: added orphan-file ${f} — Fix: the garden ratchet only shrinks`);
    }
    for (const [f, syms] of exemptExports) {
      const prev = prevExports.get(f);
      if (!prev) {
        problems.push(`${GARDEN_EXEMPT_REL}: added unused-export ${f} — Fix: the garden ratchet only shrinks`);
      } else {
        const added = [...syms].filter((s) => !prev.has(s));
        if (added.length > 0) {
          problems.push(`${GARDEN_EXEMPT_REL}: ${f} added [${added.join(", ")}] — Fix: the garden ratchet only shrinks`);
        }
      }
    }
  }

  return problems;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const args = new Set(process.argv.slice(2));
  let problems = [];
  if (args.has("--check-all")) {
    problems = [
      ...(await runUiGate(REPO_ROOT)),
      ...(await runCommentsGate(REPO_ROOT, false)),
      ...(await runGardenGate(REPO_ROOT, false)),
    ];
  } else if (args.has("--baseline-comments")) {
    problems = await runCommentsGate(REPO_ROOT, true);
  } else if (args.has("--check-comments")) {
    problems = await runCommentsGate(REPO_ROOT, false);
  } else if (args.has("--baseline-garden")) {
    problems = await runGardenGate(REPO_ROOT, true);
  } else if (args.has("--check-garden")) {
    problems = await runGardenGate(REPO_ROOT, false);
  } else if (args.has("--check-ui")) {
    problems = await runUiGate(REPO_ROOT);
  } else {
    console.error(
      "Usage: node scripts/build/ui-harness.mjs [--check-all | --check-ui | --check-comments | --baseline-comments | --check-garden | --baseline-garden]",
    );
    process.exit(2);
  }
  if (problems.length > 0) {
    for (const p of problems) console.error(p);
    process.exit(1);
  }
}
