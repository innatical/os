import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { CONTEXT, signed } from "./sign.js";

const CALVER = /^\d{2}\.([1-9]|[1-4]\d|5[0-3])\.(0|[1-9]\d*)(-beta\.[1-9]\d*)?$/;
const COMMIT = /^[0-9a-f]{40}$/;

export function isoWeek(date) {
  const day = new Date(Date.UTC(date.getUTCFullYear(), date.getUTCMonth(), date.getUTCDate()));
  day.setUTCDate(day.getUTCDate() + 4 - (day.getUTCDay() || 7));
  const year = day.getUTCFullYear();
  const week = Math.ceil(((day - Date.UTC(year, 0, 1)) / 86400000 + 1) / 7);
  return `${year % 100}.${week}`;
}

export function released(listing) {
  return listing
    .split(/\s+/)
    .map((key) => /(?:^|\/)([^/]+)\.json$/.exec(key)?.[1])
    .filter((version) => version && CALVER.test(version));
}

export function nextVersion(versions, channel, date) {
  const week = isoWeek(date);
  const count = (prefix) =>
    versions
      .filter((version) => version.startsWith(prefix) && /^\d+$/.test(version.slice(prefix.length)))
      .map((version) => Number(version.slice(prefix.length)));
  const patches = count(`${week}.`);
  const next = `${week}.${patches.length ? Math.max(...patches) + 1 : 0}`;
  if (channel === "ga") return next;
  const betas = count(`${next}-beta.`);
  return `${next}-beta.${betas.length ? Math.max(...betas) + 1 : 1}`;
}

export function promote({ web, shell, build, version, channel }) {
  if (!CALVER.test(version)) throw new Error(`${version} isn't a version like 26.50.0`);
  if (channel !== (version.includes("-") ? "beta" : "ga")) throw new Error(`${version} doesn't belong on ${channel}`);
  if (!COMMIT.test(build)) throw new Error("the web desktop build must be a full commit sha");
  if (shell.kind !== "shell-ui" || !COMMIT.test(shell.build ?? "")) throw new Error("the shell manifest isn't a shell UI build");
  if (!Number.isSafeInteger(web.built) || !web.files?.["boot.js"]) throw new Error(`the web desktop build ${build} is incomplete`);
  const manifest = { ...shell, channel, version };
  const release = {
    version,
    channel,
    build,
    shell_build: shell.build,
    web_built: web.built,
    shell_built: shell.built,
    min_os: shell.min_os,
  };
  return { manifest, release };
}

export function verified(data, signature, publicKey) {
  const message = new Uint8Array(CONTEXT.length + data.length);
  message.set(CONTEXT);
  message.set(data, CONTEXT.length);
  return ml_dsa65.verify(signature, message, publicKey);
}

export function signRelease({ dir, build, channel, seed, date = new Date() }) {
  if (seed.length !== 32) throw new Error("UI_SIGNING_KEY isn't a UI signing key");
  const keys = ml_dsa65.keygen(seed);
  const read = (name) => {
    const raw = readFileSync(resolve(dir, `${name}.json`));
    if (!verified(raw, readFileSync(resolve(dir, `${name}.sig`)), keys.publicKey)) {
      throw new Error(`${name}.json isn't signed with the UI signing key`);
    }
    return JSON.parse(raw.toString("utf8"));
  };
  const version = nextVersion(released(readFileSync(resolve(dir, "released"), "utf8")), channel, date);
  const { manifest, release } = promote({ web: read("web"), shell: read("shell"), build, version, channel });
  const raw = Buffer.from(JSON.stringify(manifest));
  writeFileSync(resolve(dir, "manifest.json"), raw);
  writeFileSync(resolve(dir, "manifest.sig"), signed(raw, keys.secretKey));
  writeFileSync(resolve(dir, "release.json"), JSON.stringify(release));
  writeFileSync(resolve(dir, "version"), version);
  return release;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [dir, build, channel] = process.argv.slice(2);
  if (!dir || !build || !["beta", "ga"].includes(channel)) {
    throw new Error("usage: bun shell/ui/scripts/sign/release.js <dir> <web desktop commit> <beta | ga>");
  }
  const seed = Buffer.from(process.env.UI_SIGNING_KEY ?? "", "base64url");
  const release = signRelease({ dir: resolve(dir), build, channel, seed });
  console.log(`UI ${release.version} (${release.channel}) is web desktop ${release.build} and shell UI ${release.shell_build}`);
}
