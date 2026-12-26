import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { checked, LIBRARY_SHA256 } from "./fetch-pdfium.mjs";

const root = path.resolve(import.meta.dirname, "..");

test("a file with other contents is refused", () => {
  assert.throws(() => checked(Buffer.from("not the library"), LIBRARY_SHA256, "pdfium.dll"), /expected fb898a1f/);
});

test("the installer stages exactly the library the app agrees to load", () => {
  const loader = fs.readFileSync(
    path.join(root, "src-tauri/crates/zeroconverter-core/src/pdf/reader/native.rs"),
    "utf8",
  );
  assert.equal(loader.match(/const HASH: &str = "([0-9a-f]{64})"/)?.[1], LIBRARY_SHA256);
});
