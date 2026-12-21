// Takes the cat's animations from the app's Logo.svelte, scoped to .kitty.
import { readFileSync, writeFileSync } from "node:fs";
let css = readFileSync("../src/lib/Logo.svelte","utf8").match(/<style>([\s\S]*)<\/style>/)[1];
for (let i; (i = css.indexOf(":global(")) >= 0; ) {
  let d = 0, j = i + 7; do { if (css[j]==="(") d++; if (css[j]===")") d--; j++; } while (d);
  css = css.slice(0,i) + css.slice(i+8, j-1) + css.slice(j);
}
css = css.replace(/^  svg /gm, "  svg.kitty ").replace(/^  \.live/gm, "  .kitty.live");
writeFileSync("src/cat.css", css);
