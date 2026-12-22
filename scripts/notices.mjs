// Collect the licences of everything built into the app into
// src-tauri/notices/THIRD-PARTY-NOTICES.txt, which the installer puts next to
// Attune.exe. Runs with `npm run dev` and `npm run build`, so it always
// matches Cargo.lock and package-lock.json; the result isn't committed.
//
// The texts come from the packages themselves. Identical ones are written
// once, under the names of every package they belong to.
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const TARGET = "x86_64-pc-windows-msvc";
/** npm packages with code or fonts in the built page (Vite and the like only build it). */
const NPM = ["svelte", "clsx", "esm-env", "@tauri-apps/api", "@fontsource-variable/fredoka", "@fontsource-variable/nunito"];
const LICENCE_FILE = /^(licen[cs]e|copying|copyright|notice|unlicense)/i;

const MIT = `Permission is hereby granted, free of charge, to any person obtaining a copy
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
const BSD3 = `Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.
3. Neither the name of the copyright holder nor the names of its contributors
   may be used to endorse or promote products derived from this software
   without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.`;

/** The licence files in a package's folder. */
const textsIn = (dir) =>
  readdirSync(dir, { withFileTypes: true })
    .filter((file) => file.isFile() && LICENCE_FILE.test(file.name) && !file.name.endsWith(".spdx"))
    .map((file) => readFileSync(join(dir, file.name), "utf8"));

/** The crates compiled into Attune: no build tools, macros or tests. */
function crates() {
  const metadata = JSON.parse(
    execFileSync("cargo", ["metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET], {
      cwd: root,
      encoding: "utf8",
      maxBuffer: 256 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    }),
  );
  const packages = new Map(metadata.packages.map((item) => [item.id, item]));
  const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
  const found = new Set();
  const visit = (id) => {
    if (found.has(id)) return;
    found.add(id);
    for (const { pkg, dep_kinds } of nodes.get(id).deps) {
      const macro = packages.get(pkg).targets.some((target) => target.kind.includes("proc-macro"));
      if (!macro && dep_kinds.some(({ kind }) => kind === null)) visit(pkg);
    }
  };
  visit(metadata.packages.find((item) => item.name === "attune").id);
  // Attune's own crates have no source: they're under LICENSE.
  return [...found].map((id) => packages.get(id)).filter((item) => item.source);
}

const entries = crates().map((item) => ({
  name: `${item.name} ${item.version}`,
  licence: item.license ?? "see its text",
  url: `https://crates.io/crates/${item.name}/${item.version}`,
  authors: item.authors.join(", ") || `the ${item.name} authors`,
  texts: textsIn(dirname(item.manifest_path)),
}));
for (const name of NPM) {
  const dir = join(root, "node_modules", name);
  const { version, license } = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
  entries.push({ name: `${name} ${version}`, licence: license, url: `https://www.npmjs.com/package/${name}/v/${version}`, authors: name, texts: textsIn(dir) });
}
// Linked in by webview2-com-sys, which doesn't mention its licence.
entries.push({
  name: "Microsoft WebView2 loader",
  licence: "BSD-3-Clause",
  url: "https://www.nuget.org/packages/Microsoft.Web.WebView2",
  authors: "Microsoft Corporation",
  texts: [],
});
entries.push({
  name: "Rust standard library",
  licence: "MIT OR Apache-2.0",
  url: "https://github.com/rust-lang/rust",
  authors: "The Rust Project contributors",
  texts: standardLibrary(),
});

/** The standard library's notices, with those of the crates inside it. (The
 *  COPYRIGHT.html beside it is the compiler's, which isn't shipped.) */
function standardLibrary() {
  const sysroot = execFileSync("rustc", ["--print", "sysroot"], { cwd: root, encoding: "utf8" }).trim();
  const file = join(sysroot, "share", "doc", "rust", "COPYRIGHT-library.html");
  if (!existsSync(file)) return [];
  const entities = { lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " ", amp: "&" };
  const text = readFileSync(file, "utf8")
    .replace(/<(style|script|head)\b[\s\S]*?<\/\1>/gi, "")
    .replace(/<[^>]+>/g, "")
    .replace(/&#(x?)([0-9a-f]+);/gi, (_, hex, code) => String.fromCodePoint(parseInt(code, hex ? 16 : 10)))
    .replace(/&(lt|gt|quot|apos|nbsp|amp);/g, (_, name) => entities[name])
    .replace(/\n\s*\n\s*\n/g, "\n\n");
  return [text];
}

// A few packages leave their licence's text out: use the standard one.
for (const entry of entries.filter(({ texts }) => !texts.length)) {
  const copyright = `Copyright (c) ${entry.authors}`;
  if (/\bMIT\b/.test(entry.licence)) entry.texts = [`${copyright}\n\n${MIT}`];
  else if (entry.licence === "BSD-3-Clause") entry.texts = [`${copyright}\n\n${BSD3}`];
  else entry.texts = entries.find((other) => other.licence === entry.licence && other.texts.length)?.texts ?? [];
  if (!entry.texts.length) throw new Error(`${entry.name} (${entry.licence}) comes without a licence text; add it to scripts/notices.mjs`);
}

const byText = new Map();
for (const entry of entries) {
  for (const raw of entry.texts) {
    const text = raw.replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n").replace(/[ \t]+$/gm, "").trim();
    // Same words, wrapped differently: the same text.
    const key = text.replace(/\s+/g, " ");
    if (!byText.has(key)) byText.set(key, { text, names: new Set() });
    byText.get(key).names.add(entry.name);
  }
}

const byName = (a, b) => a.localeCompare(b, "en");
const RULE = "=".repeat(78);
const out = [
  "Attune is free software under the GNU Affero General Public License, version 3",
  "(LICENSE.txt, next to this file). Its source is at https://github.com/curlily/Attune",
  "",
  "It is built with the software below, each under its own licence. The licence",
  "texts follow the list.",
  "",
  ...entries.map(({ name, licence, url }) => `${name} (${licence})\n    ${url}`).sort(byName),
  ...[...byText.values()].map(({ text, names }) => `\n${RULE}\n${[...names].sort(byName).join(", ")}\n${RULE}\n\n${text}`),
  "",
].join("\n");

const folder = join(root, "src-tauri", "notices");
mkdirSync(folder, { recursive: true });
writeFileSync(join(folder, "THIRD-PARTY-NOTICES.txt"), out.replaceAll("\n", "\r\n"));
console.log(`Licence notices: ${entries.length} packages, ${byText.size} texts, ${Math.round(out.length / 1024)} KiB`);
