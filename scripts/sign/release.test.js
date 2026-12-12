import { expect, test } from "bun:test";
import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isoWeek, nextVersion, promote, released, signRelease } from "./release.js";
import { signed } from "./sign.js";

const build = "c".repeat(40);
const os = "e".repeat(40);
const web = { built: 100, files: { "boot.js": "x" } };
const shell = { kind: "shell-ui", channel: "dev", version: null, build: os, os, built: 90, min_os: "26.50.0", protocol: 1, files: {} };
const thursday = new Date("2026-12-10T12:00:00Z");

test("numbers by ISO week", () => {
  expect(isoWeek(thursday)).toBe("26.50");
  expect(isoWeek(new Date("2027-01-01T00:00:00Z"))).toBe("26.53");
  expect(isoWeek(new Date("2027-01-04T00:00:00Z"))).toBe("27.1");
});

test("counts UI releases on their own", () => {
  expect(nextVersion([], "beta", thursday)).toBe("26.50.0-beta.1");
  expect(nextVersion([], "ga", thursday)).toBe("26.50.0");
  expect(nextVersion(["26.50.0-beta.1", "26.50.0-beta.2"], "beta", thursday)).toBe("26.50.0-beta.3");
  expect(nextVersion(["26.50.0-beta.2"], "ga", thursday)).toBe("26.50.0");
  expect(nextVersion(["26.50.0", "26.50.1"], "beta", thursday)).toBe("26.50.2-beta.1");
  expect(nextVersion(["26.49.4"], "ga", thursday)).toBe("26.50.0");
});

test("reads released versions from an R2 listing", () => {
  expect(released("desktop/releases/26.50.0.json\tdesktop/releases/26.50.1-beta.1.json\n")).toEqual(["26.50.0", "26.50.1-beta.1"]);
  expect(released("None\n")).toEqual([]);
});

test("promotes dev builds without changing what was built", () => {
  const { manifest, release } = promote({ web, shell, build, version: "26.50.2", channel: "ga" });
  expect(manifest).toEqual({ ...shell, channel: "ga", version: "26.50.2" });
  expect(release).toEqual({ version: "26.50.2", channel: "ga", build, shell_build: os, web_built: 100, shell_built: 90, min_os: "26.50.0" });
  expect(() => promote({ web, shell, build, version: "26.50.2", channel: "beta" })).toThrow();
  expect(() => promote({ web, shell: { ...shell, kind: "web" }, build, version: "26.50.2", channel: "ga" })).toThrow();
  expect(() => promote({ web: { built: 1, files: {} }, shell, build, version: "26.50.2", channel: "ga" })).toThrow();
  expect(() => promote({ web, shell, build: "abc", version: "26.50.2", channel: "ga" })).toThrow();
});

test("signs a release only from builds signed with the same key", () => {
  const seed = new Uint8Array(32).fill(7);
  const { secretKey } = ml_dsa65.keygen(seed);
  const other = ml_dsa65.keygen(new Uint8Array(32).fill(8)).secretKey;
  const dir = mkdtempSync(join(tmpdir(), "ui-release-"));
  const put = (name, body, key = secretKey) => {
    const raw = Buffer.from(JSON.stringify(body));
    writeFileSync(join(dir, `${name}.json`), raw);
    writeFileSync(join(dir, `${name}.sig`), signed(raw, key));
  };
  try {
    writeFileSync(join(dir, "released"), "desktop/releases/26.50.0-beta.1.json\n");
    put("web", web);
    put("shell", shell);
    expect(signRelease({ dir, build, channel: "beta", seed, date: thursday }).version).toBe("26.50.0-beta.2");
    expect(readFileSync(join(dir, "version"), "utf8")).toBe("26.50.0-beta.2");
    expect(JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8")).version).toBe("26.50.0-beta.2");

    put("shell", shell, other);
    expect(() => signRelease({ dir, build, channel: "beta", seed, date: thursday })).toThrow("shell.json isn't signed");

    put("shell", shell);
    writeFileSync(join(dir, "web.json"), JSON.stringify({ ...web, built: 101 }));
    expect(() => signRelease({ dir, build, channel: "beta", seed, date: thursday })).toThrow("web.json isn't signed");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
