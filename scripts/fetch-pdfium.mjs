// Stages the PDFium library that the installer carries next to the app.
//
//   node scripts/fetch-pdfium.mjs            uses the staged file, or downloads it
//   node scripts/fetch-pdfium.mjs <path>     stages a copy you already have
//
// The file is never committed. Both the download and the library itself are
// checked against pinned SHA-256 sums, and the app checks the library again
// before loading it (pdf/reader/native.rs). Change all pins together.
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { isMain } from "./is-main.mjs";

// pypdfium2 5.13.0 for Windows x64: PDFium 153.0.7999.0 from
// bblanchon/pdfium-binaries, built without V8 and XFA.
const PACKAGE = {
  url: "https://files.pythonhosted.org/packages/5d/99/a37b6b902457569468ed5908c94e56cb6c4032541f02cf89f723d42a9148/pypdfium2-5.13.0-py3-none-win_amd64.whl",
  sha256: "47dcca2a8d507b5fd24f94c3c9d48fb379430f097bc20f01beff6c963ffbcedb",
  entry: "pypdfium2_raw/pdfium.dll",
};
export const LIBRARY_SHA256 = "fb898a1f5ace57805834f390407500bdb6ef93eff326a252ad334a8aae809d8e";

const root = path.resolve(import.meta.dirname, "..");
export const staged = path.join(root, "src-tauri", "pdfium", "pdfium.dll");

const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

export function checked(bytes, expected, what) {
  const actual = sha256(bytes);
  if (actual !== expected) throw new Error(`${what} has SHA-256 ${actual}, expected ${expected}.`);
  return bytes;
}

async function download() {
  console.log(`Downloading ${PACKAGE.url}`);
  const response = await fetch(PACKAGE.url);
  if (!response.ok) throw new Error(`The PDFium package could not be downloaded (HTTP ${response.status}).`);
  const wheel = checked(Buffer.from(await response.arrayBuffer()), PACKAGE.sha256, "The PDFium package");
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "zc-pdfium-"));
  try {
    const archive = path.join(dir, "package.zip");
    const out = path.join(dir, "pdfium.dll");
    fs.writeFileSync(archive, wheel);
    execFileSync(
      "powershell",
      [
        "-NoProfile",
        "-Command",
        "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.IO.Compression.FileSystem; " +
          "$zip=[IO.Compression.ZipFile]::OpenRead($env:ZC_ARCHIVE); " +
          "try { [IO.Compression.ZipFileExtensions]::ExtractToFile($zip.GetEntry($env:ZC_ENTRY), $env:ZC_OUT) } finally { $zip.Dispose() }",
      ],
      { stdio: "inherit", env: { ...process.env, ZC_ARCHIVE: archive, ZC_ENTRY: PACKAGE.entry, ZC_OUT: out } },
    );
    return fs.readFileSync(out);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

export async function stage(source) {
  if (!source && fs.existsSync(staged) && sha256(fs.readFileSync(staged)) === LIBRARY_SHA256) return staged;
  const bytes = checked(source ? fs.readFileSync(source) : await download(), LIBRARY_SHA256, "pdfium.dll");
  fs.mkdirSync(path.dirname(staged), { recursive: true });
  fs.writeFileSync(staged, bytes);
  return staged;
}

if (isMain(import.meta.url)) console.log(`Staged ${path.relative(root, await stage(process.argv[2]))}`);
