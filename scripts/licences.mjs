// Writes the licences of the open-source parts of the app, for its About window.
//
// Usage: node scripts/licences.mjs OUTPUT [TARGET]
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const [output, target = "aarch64-apple-darwin"] = process.argv.slice(2);
if (!output) throw new Error("usage: licences.mjs OUTPUT [TARGET]");
const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const args = ["metadata", "--format-version", "1", "--locked", "--filter-platform", target];
const metadata = JSON.parse(execFileSync("cargo", args, { cwd: root, maxBuffer: 1 << 28 }));
const packages = new Map(metadata.packages.map((p) => [p.id, p]));
const nodes = new Map(metadata.resolve.nodes.map((n) => [n.id, n]));

// What ends up in the two programs: not what only builds or tests them.
const parts = new Set();
const visit = (id) => {
  if (parts.has(id)) return;
  parts.add(id);
  for (const { pkg, dep_kinds } of nodes.get(id).deps) if (dep_kinds.some((d) => d.kind === null)) visit(pkg);
};
for (const p of metadata.packages) if (["pi-desktop", "pi-host"].includes(p.name) && !p.source) visit(p.id);

const isLicence = (name) => /^(licen[cs]e|copying|notice|copyright|unlicense)/i.test(name);
function texts(p) {
  const folder = dirname(p.manifest_path);
  const names = readdirSync(folder).filter(isLicence);
  if (p.license_file) names.push(p.license_file);
  const files = [...new Set(names.map((name) => join(folder, name)))].filter((f) => existsSync(f));
  return files.flatMap((f) => {
    try {
      return [readFileSync(f, "utf8").replace(/\r\n/g, "\n").trim()];
    } catch {
      return []; // A folder.
    }
  });
}

const apache = texts(metadata.packages.find((p) => p.name === "anyhow")).find((t) => t.includes("Apache License"));
const mit = (holder) => `MIT License

Copyright (c) ${holder}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.`;
/** For a package that names its licence and does not bring the text. */
function standardText(p) {
  const licence = p.license ?? "";
  if (licence.includes("Apache-2.0")) return apache;
  if (licence.includes("MIT")) return mit(p.authors.join(", ") || `the authors of ${p.name}`);
  throw new Error(`${p.name} ${p.version} has no licence text, and its licence is ${licence || "not named"}`);
}

const byText = new Map();
const add = (text, name) => byText.set(text, [...(byText.get(text) ?? []), name]);
/** Where the source is, which the MPL asks for. */
const source = (p) =>
  p.source.startsWith("registry+") ? `https://crates.io/crates/${p.name}/${p.version}` : p.source.replace(/^git\+/, "");
const list = [...parts].map((id) => packages.get(id)).filter((p) => p.source);
list.sort((a, b) => a.name.localeCompare(b.name));
for (const p of list) {
  const found = texts(p);
  for (const text of found.length ? found : [standardText(p)]) add(text, `${p.name} ${p.version}, ${source(p)}`);
}
add(apache, "the Rust standard library");

const example = ["run", "--quiet", "--locked", "-p", "pi-desktop", "--example", "syntax-licences"];
const syntaxes = execFileSync("cargo", example, { cwd: root, encoding: "utf8", maxBuffer: 1 << 28 });
const rule = "=".repeat(80);
const sections = [...byText].map(([text, names]) => `${rule}\n${[...new Set(names)].join("\n")}\n${rule}\n\n${text}\n`);
const head = "Pi Desktop is made with the work of others. These are its parts and their licences.\n";
const tail = `${rule}\nThe syntax definitions that colour code\n${rule}\n\n${syntaxes.replace(/<[^>\n]*(details|summary)>/g, "")}`;
writeFileSync(output, [head, ...sections, tail].join("\n"));
