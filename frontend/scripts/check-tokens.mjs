// Verifies that the extracted design tokens match the frozen prototype source
// (decision D1) and that no page-specific hexadecimal color leaks outside the
// theme files (acceptance criterion CA-01). Run via: node scripts/check-tokens.mjs
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..");
const stylesDir = join(root, "src", "styles");
const srcDir = join(root, "src");

const DEFAULT_PROTOTYPE = "/home/dimtech/Desktop/Geoffrey/a2a-app/docs/a2a-studio.html";
const HEX = /#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})\b/;

const errors = [];
const notes = [];

function readText(path) {
  return readFileSync(path, "utf8");
}

function customProps(block) {
  const map = new Map();
  // A declaration ends at a semicolon or at the closing brace of the block, so
  // the last token (which has no trailing semicolon before "}") is captured too.
  const re = /--([a-z0-9-]+)\s*:\s*([^;}]+)[;}]/gi;
  let match;
  while ((match = re.exec(block)) !== null) {
    map.set(match[1].trim(), match[2].trim().replace(/\s+/g, " "));
  }
  return map;
}

function extractBlock(css, selectorRe) {
  const match = css.match(selectorRe);
  return match ? match[0] : null;
}

// 1. Read the frozen reference blocks and digest from TOKENS_SOURCE.md.
const sourceDoc = readText(join(stylesDir, "TOKENS_SOURCE.md"));
const fenced = [...sourceDoc.matchAll(/```css\n([\s\S]*?)```/g)].map((m) => m[1].trim());
if (fenced.length < 2) {
  errors.push("TOKENS_SOURCE.md must contain the Light and Dark reference blocks.");
}
const refLightBlock = fenced[0] ?? "";
const refDarkBlock = fenced[1] ?? "";
const declaredDigest = (sourceDoc.match(/SHA-256 `([0-9a-f]{64})`/) ?? [])[1];

// 2. Reconcile against the live prototype when present.
const prototypePath = process.env.PROTOTYPE_HTML || DEFAULT_PROTOTYPE;
if (existsSync(prototypePath)) {
  const bytes = readFileSync(prototypePath);
  const digest = createHash("sha256").update(bytes).digest("hex");
  if (declaredDigest && digest !== declaredDigest) {
    errors.push(`Prototype digest mismatch: declared ${declaredDigest}, found ${digest}.`);
  }
  const html = bytes.toString("utf8");
  const protoLight = extractBlock(html, /:root\{[^}]*\}/);
  const protoDark = extractBlock(html, /\[data-theme=dark\][^{]*\{[^}]*\}/);
  if (!protoLight || !protoDark) {
    errors.push("Could not extract :root / [data-theme=dark] blocks from the prototype.");
  } else {
    if (protoLight.trim() !== refLightBlock.trim()) {
      errors.push("Light reference block differs from the live prototype :root block.");
    }
    if (protoDark.trim() !== refDarkBlock.trim()) {
      errors.push("Dark reference block differs from the live prototype [data-theme=dark] block.");
    }
  }
  notes.push(`Prototype verified at ${prototypePath} (sha256 ${digest}).`);
} else {
  notes.push(
    `Prototype not present at ${prototypePath}; compared against frozen reference blocks. Expected digest ${declaredDigest}.`,
  );
}

// 3. Compare token names and values against the split style files.
const refLight = customProps(refLightBlock);
const refDark = customProps(refDarkBlock);
const lightCss = customProps(readText(join(stylesDir, "light.css")));
const darkCss = customProps(readText(join(stylesDir, "dark.css")));
const tokensCss = customProps(readText(join(stylesDir, "tokens.css")));

function compare(name, expected, actualMap, file) {
  const actual = actualMap.get(name);
  if (actual === undefined) {
    errors.push(`Missing token --${name} in ${file}.`);
  } else if (actual.toLowerCase() !== expected.toLowerCase()) {
    errors.push(`Token --${name} in ${file} is "${actual}", expected "${expected}".`);
  }
}

for (const [name, value] of refLight) {
  if (name === "radius") {
    compare(name, value, tokensCss, "tokens.css");
  } else {
    compare(name, value, lightCss, "light.css");
  }
}
for (const [name, value] of refDark) {
  compare(name, value, darkCss, "dark.css");
}

// 4. No hexadecimal color outside light.css and dark.css.
const allowHex = new Set([join(stylesDir, "light.css"), join(stylesDir, "dark.css")]);
function walk(dir) {
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) {
      walk(full);
      continue;
    }
    if (!/\.(css|ts|tsx)$/.test(entry) || allowHex.has(full)) {
      continue;
    }
    const line = readText(full).split("\n").find((l) => HEX.test(l));
    if (line) {
      errors.push(`Hexadecimal color found in ${relative(root, full)}: ${line.trim()}`);
    }
  }
}
walk(srcDir);

for (const note of notes) {
  console.log(`check-tokens: ${note}`);
}
if (errors.length > 0) {
  console.error("check-tokens FAILED:");
  for (const error of errors) {
    console.error(`  - ${error}`);
  }
  process.exit(1);
}
console.log("check-tokens OK: tokens match the frozen prototype and no stray hex colors.");
