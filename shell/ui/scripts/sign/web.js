import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { signed } from "./sign.js";

export const FILES = ["boot.js", "innatical-web.js", "innatical-web_bg.wasm"];

export function webManifest(dir, built) {
  const files = Object.fromEntries(
    FILES.map((name) => {
      const path = resolve(dir, name);
      if (!existsSync(path)) throw new Error(`${path} is missing; build first`);
      return [name, createHash("sha256").update(readFileSync(path)).digest("hex")];
    }),
  );
  return { built, files };
}

function key() {
  const value = process.env.UI_SIGNING_KEY || readFileSync(resolve(homedir(), ".config/innatical/ui-signing.key"), "utf8");
  const seed = Buffer.from(value.trim(), "base64url");
  if (seed.length !== 32) throw new Error("UI_SIGNING_KEY isn't a UI signing key");
  return ml_dsa65.keygen(seed).secretKey;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [dir] = process.argv.slice(2);
  if (!dir) throw new Error("usage: bun shell/ui/scripts/sign/web.js <dir>");
  const raw = Buffer.from(JSON.stringify(webManifest(resolve(dir), Math.floor(Date.now() / 1000))));
  writeFileSync(resolve(dir, "manifest.json"), raw);
  writeFileSync(resolve(dir, "manifest.sig"), signed(raw, key()));
  console.log(`signed the web desktop in ${dir}`);
}
