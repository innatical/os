import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const ARCHES = ["amd64", "arm64"];
export const BINARY = "innos-desktop-ui";
export const CONTEXT = new TextEncoder().encode("innatical desktop\n");

const root = resolve(import.meta.dirname, "../..");
const VERSION = /^\d+\.\d+\.\d+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$/;
const COMMIT = /^[0-9a-f]{40}$/;

export function protocolVersion(source) {
  const version = /^pub const VERSION: u32 = (\d+);$/m.exec(source)?.[1];
  if (!version) throw new Error("the shell protocol doesn't declare a VERSION");
  return Number(version);
}

export function shellManifest({ dir, build, minOs, protocol, built }) {
  if (!VERSION.test(minOs)) throw new Error(`crates/innos-desktop-ui/min-os: ${minOs} isn't a version like 0.2.0`);
  if (!COMMIT.test(build)) throw new Error("the build must be a full commit sha");
  const files = Object.fromEntries(
    ARCHES.map((arch) => {
      const name = `${arch}/${BINARY}`;
      return [name, createHash("sha256").update(readFileSync(resolve(dir, name))).digest("hex")];
    }),
  );
  return { kind: "shell-ui", channel: "dev", version: null, build, os: build, built, min_os: minOs, protocol, files };
}

export function signed(manifest, secretKey) {
  const message = new Uint8Array(CONTEXT.length + manifest.length);
  message.set(CONTEXT);
  message.set(manifest, CONTEXT.length);
  return ml_dsa65.sign(message, secretKey);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [dir, build] = process.argv.slice(2);
  if (!dir || !build) throw new Error("usage: bun scripts/sign/sign.js <dir> <os commit>");
  const seed = Buffer.from(process.env.UI_SIGNING_KEY ?? "", "base64url");
  if (seed.length !== 32) throw new Error("UI_SIGNING_KEY isn't a UI signing key");
  const manifest = shellManifest({
    dir: resolve(dir),
    build,
    minOs: readFileSync(resolve(root, "crates/innos-desktop-ui/min-os"), "utf8").trim(),
    protocol: protocolVersion(readFileSync(resolve(root, "crates/innos-desktop-protocol/src/lib.rs"), "utf8")),
    built: Math.floor(Date.now() / 1000),
  });
  const raw = Buffer.from(JSON.stringify(manifest));
  writeFileSync(resolve(dir, "manifest.json"), raw);
  writeFileSync(resolve(dir, "manifest.sig"), signed(raw, ml_dsa65.keygen(seed).secretKey));
  console.log(`signed shell UI ${build} (protocol ${manifest.protocol}, innatical OS ${manifest.min_os} and newer)`);
}
