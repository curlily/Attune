// Render every copy of the Attune cat from its master, src/lib/cat.ts:
//
// - the app icons (src-tauri/icons, through `tauri icon`) and the light
//   taskbar's icon (icon-light.png): the cat on its rounded tile;
// - the tray pictures (tray-16.png … tray-32.png): the bare head in white,
//   one per size Windows draws the tray at, so it's never scaled, and each
//   with room for the status mark (tray-16-marked.png …);
// - the site's icon (site/assets/icon.png);
// - the cat inside the installer pages and the site's index.html, between
//   `<!-- cat -->` and `<!-- /cat -->`.
//
// Windows only: renders with Microsoft Edge (headless). Afterwards run
// scripts/render-installer-images.sh for the installer's bitmaps.
//
//   node scripts/render-icons.mjs

import { execFileSync, execSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { catMarkup, viewBox } from "../src/lib/cat.ts";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const at = (path) => join(root, path);

const DARK = "#1a1b23";
const LIGHT = "#f4f4f7";
/** The cat's margin on its tile, as a share of the side (as in Logo.svelte). */
const TILE_MARGIN = 0.14;

const EDGE = [
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
  "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
].find(existsSync);
if (!EDGE) throw new Error("Microsoft Edge is needed to render the icons");

/** The cat on its rounded tile, as an SVG document of `size` pixels. */
function tile(size, { background = DARK, color = "#fff" } = {}) {
  const box = viewBox(TILE_MARGIN);
  const [x, y, side] = box.split(" ").map(Number);
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="${box}" color="${color}">` +
    `<rect x="${x}" y="${y}" width="${side}" height="${side}" rx="${side * 0.27}" fill="${background}"/>` +
    `${catMarkup("rest", "cat")}</svg>`
  );
}

/** While the tray shows a status mark, the head is this much smaller, in
 *  the upper right, so the mark has the lower left corner to itself. */
const MARKED_SCALE = 0.88;

/** The bare head, filling the picture, or making room for the mark. */
function bare(size, { marked = false } = {}) {
  let [x, y, side] = viewBox().split(" ").map(Number);
  if (marked) {
    const larger = side / MARKED_SCALE;
    x -= larger - side;
    side = larger;
  }
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="${x} ${y} ${side} ${side}" color="#fff">` +
    `${catMarkup("rest", "cat")}</svg>`
  );
}

/** The faces the site's chat uses, one symbol each. */
function siteFaces() {
  return ["rest", "happy", "hurry"]
    .map((pose) => `<symbol id="cat-${pose}" viewBox="${viewBox()}">${catMarkup(pose, `cut-${pose}`)}</symbol>`)
    .join("");
}

const work = mkdtempSync(join(tmpdir(), "attune-icons-"));

/** Render an SVG document to a PNG with a transparent background. */
function render(svg, size, out) {
  const page = join(work, "page.html");
  writeFileSync(
    page,
    `<!doctype html><style>html,body{margin:0;background:transparent;overflow:hidden}svg{display:block}</style>${svg}`,
  );
  execFileSync(EDGE, [
    "--headless",
    "--disable-gpu",
    "--hide-scrollbars",
    "--force-device-scale-factor=1",
    "--default-background-color=00000000",
    `--user-data-dir=${join(work, "profile")}`,
    `--window-size=${size},${size}`,
    `--screenshot=${out}`,
    pathToFileURL(page).href,
  ], { stdio: "ignore" });
  const png = readFileSync(out);
  const width = png.readUInt32BE(16);
  const height = png.readUInt32BE(20);
  if (width !== size || height !== size) {
    throw new Error(`${out} came out ${width}×${height}, not ${size}×${size}`);
  }
  console.log(`Rendered ${out.replace(root, ".")}`);
}

/** Put `markup` between the cat markers in an HTML file. */
function embed(path, markup) {
  const file = at(path);
  const text = readFileSync(file, "utf8");
  const marked = /(<!-- cat -->)[\s\S]*?(<!-- \/cat -->)/;
  if (!marked.test(text)) throw new Error(`${path} has no <!-- cat --> markers`);
  writeFileSync(file, text.replace(marked, `$1${markup}$2`));
  console.log(`Updated ${path}`);
}

try {
  // The app icons: tauri derives every size and format from one big tile.
  const source = join(work, "source.png");
  render(tile(1024), 1024, source);
  execSync(`npx tauri icon "${source}" --output "${at("src-tauri/icons")}"`, { cwd: root, stdio: "inherit" });
  // It makes phone icons and sizes too; Attune ships only the Windows set.
  for (const extra of ["android", "ios", "64x64.png"]) rmSync(at(`src-tauri/icons/${extra}`), { recursive: true, force: true });
  render(tile(256, { background: LIGHT, color: DARK }), 256, at("src-tauri/icons/icon-light.png"));
  render(tile(256), 256, at("site/assets/icon.png"));
  // Windows draws the tray at 16 px per 100 % of scaling: 16, 20, 24, 32.
  for (const size of [16, 20, 24, 32]) {
    render(bare(size), size, at(`src-tauri/icons/tray-${size}.png`));
    render(bare(size, { marked: true }), size, at(`src-tauri/icons/tray-${size}-marked.png`));
  }

  // The page copies, as inline SVG in currentColor.
  embed("site/index.html", siteFaces());
  embed(
    "src-tauri/installer/sidebar.html",
    `<svg class="face" viewBox="${viewBox()}" aria-hidden="true">${catMarkup("rest", "cat")}</svg>`,
  );
  embed("src-tauri/installer/header.html", tile(80).replace(/ width="80" height="80"/, ' aria-hidden="true"'));
} finally {
  rmSync(work, { recursive: true, force: true });
}
