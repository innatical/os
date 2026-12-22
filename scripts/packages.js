import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const LIFETIME = 30 * 24 * 3600;

const root = resolve(import.meta.dirname, "..");
const MANAGERS = ["apt", "dnf", "zypper", "pacman"];
const FIELDS = ["id", "about", "managers", "names", "versions", "from", "before"];
const NAME = /^[A-Za-z0-9+._:-]+$/;
const VERSION = /^[A-Za-z0-9+._:~-]+$/;

function entry(value, index) {
  const fail = (what) => {
    throw new Error(`packaging/packages.json: entry ${index + 1} ${what}`);
  };
  const unknown = Object.keys(value).filter((key) => !FIELDS.includes(key));
  if (unknown.length) fail(`has unknown fields ${unknown.join(", ")}`);
  if (typeof value.id !== "string" || !/^[a-z0-9-]+$/.test(value.id)) fail("needs an id like xz-2024");
  if (typeof value.about !== "string" || !value.about.trim()) fail("needs about, a sentence people will read");
  const managers = value.managers ?? [];
  if (!Array.isArray(managers) || !managers.every((m) => MANAGERS.includes(m))) fail(`managers are ${MANAGERS.join(", ")}`);
  if (!Array.isArray(value.names) || !value.names.length || !value.names.every((n) => NAME.test(n))) fail("needs package names");
  const versions = value.versions ?? [];
  if (!Array.isArray(versions) || !versions.every((v) => VERSION.test(v))) fail("has a bad version");
  for (const key of ["from", "before"]) {
    if (value[key] !== undefined && !VERSION.test(value[key])) fail(`has a bad ${key}`);
  }
  if (!versions.length && value.from === undefined && value.before === undefined) {
    fail("needs versions, from or before, or it would block every version");
  }
  return {
    id: value.id,
    about: value.about.trim(),
    managers,
    names: value.names,
    versions,
    ...(value.from === undefined ? {} : { from: value.from }),
    ...(value.before === undefined ? {} : { before: value.before }),
  };
}

export function packages(source, issued) {
  const unknown = Object.keys(source).filter((key) => key !== "entries");
  if (unknown.length) throw new Error(`packaging/packages.json: unknown fields ${unknown.join(", ")}`);
  const entries = (source.entries ?? []).map(entry);
  const ids = new Set(entries.map((e) => e.id));
  if (ids.size !== entries.length) throw new Error("packaging/packages.json: ids must be unique");
  return { kind: "packages", issued, expires: issued + LIFETIME, entries };
}

export function writePackages(out) {
  const source = JSON.parse(readFileSync(resolve(root, "packaging/packages.json"), "utf8"));
  const body = packages(source, Math.floor(Date.now() / 1000));
  mkdirSync(out, { recursive: true });
  writeFileSync(resolve(out, "packages.json"), JSON.stringify(body));
  return body;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [out] = process.argv.slice(2);
  if (!out) throw new Error("usage: bun scripts/packages.js <dir>");
  const body = writePackages(resolve(out));
  console.log(`listed ${body.entries.length} blocked packages, valid until ${new Date(body.expires * 1000).toISOString()}`);
}
