import { createRequire } from "node:module";
import { readFileSync, writeFileSync } from "node:fs";

const FREE = {
  "battery-bolt": "battery-full",
  bluetooth: "tower-broadcast",
  browser: "window-maximize",
  "grid-2": "table-cells-large",
  "shield-check": "shield-halved",
  speaker: "volume-high",
  watch: "clock",
  "wifi-slash": "ban",
};

const SHRINK = {
  bluetooth: 0.75,
};

const [packageDir, out, list] = process.argv.slice(2);
const pro = packageDir.includes("pro-");
const icons = createRequire(import.meta.url)(packageDir);
const names = readFileSync(list, "utf8").split(/\s+/).filter(Boolean);
const key = (name) => "fa" + name.split("-").map((p) => p[0].toUpperCase() + p.slice(1)).join("");

let rs = "pub const FA: &[(&str, &str)] = &[\n";
for (const name of names) {
  const def = icons[key(name)] ?? (!pro && FREE[name] && icons[key(FREE[name])]);
  if (!def) throw new Error(`missing icon ${name}`);
  const [w, h, , , path] = def.icon;
  const d = Array.isArray(path) ? path.join(" ") : path;
  const pad = ((1 / (SHRINK[name] ?? 1) - 1) * h) / 2;
  const box = [-pad, -pad, w + 2 * pad, h + 2 * pad].map((n) => +n.toFixed(2)).join(" ");
  rs += `    ("${name}", r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="${box}"><path d="${d}"/></svg>"#),\n`;
}
writeFileSync(out, rs + "];\n");
