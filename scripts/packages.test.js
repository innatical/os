import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { LIFETIME, packages } from "./packages.js";

const xz = {
  id: "xz-2024",
  about: "The xz 5.6.0 and 5.6.1 releases carry a backdoor.",
  managers: ["apt"],
  names: ["xz-utils", "liblzma5"],
  from: "5.6.0",
  before: "5.6.2",
};

test("the committed list is valid", () => {
  const source = JSON.parse(readFileSync(resolve(import.meta.dirname, "../packaging/packages.json"), "utf8"));
  expect(packages(source, 1).kind).toBe("packages");
});

test("lists what the os repo expects", () => {
  expect(packages({ entries: [xz] }, 10)).toEqual({
    kind: "packages",
    issued: 10,
    expires: 10 + LIFETIME,
    entries: [{ ...xz, versions: [] }],
  });
});

test("refuses entries innos couldn't use", () => {
  expect(() => packages({ entries: [{ ...xz, from: undefined, before: undefined }] }, 1)).toThrow();
  expect(() => packages({ entries: [{ ...xz, managers: ["brew"] }] }, 1)).toThrow();
  expect(() => packages({ entries: [{ ...xz, names: ["xz; rm -rf /"] }] }, 1)).toThrow();
  expect(() => packages({ entries: [{ ...xz, about: "" }] }, 1)).toThrow();
  expect(() => packages({ entries: [xz, xz] }, 1)).toThrow();
  expect(() => packages({ entries: [], reason: "x" }, 1)).toThrow();
});
