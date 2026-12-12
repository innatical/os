import { expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { FILES, webManifest } from "./web.js";

test("lists the shipped files with their hashes", () => {
  const dir = mkdtempSync(join(tmpdir(), "web-manifest-"));
  try {
    for (const name of FILES) writeFileSync(join(dir, name), name);
    writeFileSync(join(dir, "index.html"), "not shipped");
    const manifest = webManifest(dir, 5);
    expect(manifest.built).toBe(5);
    expect(Object.keys(manifest.files)).toEqual(FILES);
    expect(manifest.files["boot.js"]).toMatch(/^[0-9a-f]{64}$/);
    rmSync(join(dir, "boot.js"));
    expect(() => webManifest(dir, 5)).toThrow("boot.js is missing");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
