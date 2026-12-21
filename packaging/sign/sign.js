import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const CONTEXT = new TextEncoder().encode("innos/release/v1\n");

const pinned = resolve(import.meta.dirname, "../../crates/innos-core/src/os.pub");

export function signed(data, secretKey) {
  const message = new Uint8Array(CONTEXT.length + data.length);
  message.set(CONTEXT);
  message.set(data, CONTEXT.length);
  return ml_dsa65.sign(message, secretKey);
}

export function keys(text) {
  const seed = Buffer.from(text ?? "", "base64url");
  if (seed.length !== 32) throw new Error("OS_SIGNING_KEY isn't an OS signing key");
  return ml_dsa65.keygen(seed);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [file] = process.argv.slice(2);
  if (!file) throw new Error("usage: bun packaging/sign/sign.js <file>");
  const { publicKey, secretKey } = keys(process.env.OS_SIGNING_KEY);
  if (Buffer.from(publicKey).toString("base64") !== readFileSync(pinned, "utf8").trim()) {
    throw new Error("OS_SIGNING_KEY doesn't match crates/innos-core/src/os.pub");
  }
  writeFileSync(`${file}.sig`, signed(readFileSync(file), secretKey));
  console.log(`signed ${file}`);
}
