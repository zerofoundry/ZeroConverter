// Builds the installer and writes the files for a GitHub Release.
//
//   TAURI_SIGNING_PRIVATE_KEY=<path to key> node scripts/release.mjs
//     builds everything here. The installer has no Windows signature.
//
//   node scripts/release.mjs --unsigned
//     what GitHub Actions runs before SignPath: the installer and the command
//     line zip only. Needs no key.
//
//   node scripts/release.mjs --check-signed <installer>
//     checks the Windows signature that came back from SignPath.
//
//   TAURI_SIGNING_PRIVATE_KEY=<path to key> node scripts/release.mjs --signed <folder>
//     checks it again and writes the rest around that installer. The folder
//     holds the two files of the "Signed release" run. The updater signature
//     and the sums come last, because signing changes the file.
//
// Output in release/: the installer, its .sig, latest.json (what installed
// apps read to find the update), the command line as a zip with its license
// files, and SHA256SUMS.txt. Both carry licenses/THIRD_PARTY_LICENSES.txt,
// the full list of third-party packages, made fresh here. Upload all of them to a GitHub Release tagged
// v<version>, then publish it; apps pick it up within a day.
import { execFileSync, execSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { stage } from "./fetch-pdfium.mjs";
import { isMain } from "./is-main.mjs";

const root = path.resolve(import.meta.dirname, "..");
const tauriDir = path.join(root, "src-tauri");
const conf = JSON.parse(fs.readFileSync(path.join(tauriDir, "tauri.conf.json"), "utf8"));
const version = conf.version;
const repo = "zerofoundry/ZeroConverter";

const installer = `${conf.productName}_${version}_x64-setup.exe`;
const cliName = `zeroconverter-cli_${version}_x64`;
const out = path.join(root, "release");
const tauri = path.join(root, "node_modules", "@tauri-apps", "cli", "tauri.js");
const sha256 = (file) => createHash("sha256").update(fs.readFileSync(file)).digest("hex");

function needKey() {
  if (process.env.TAURI_SIGNING_PRIVATE_KEY) return;
  console.error("Set TAURI_SIGNING_PRIVATE_KEY to the updater key (path or contents).");
  process.exit(1);
}

function emptyOut() {
  fs.rmSync(out, { recursive: true, force: true });
  fs.mkdirSync(out, { recursive: true });
}

/** Builds the installer and the command line zip into release/. */
async function build() {
  // Where Cargo really puts things (CARGO_TARGET_DIR, config, or the default).
  const target = JSON.parse(
    execSync("cargo metadata --format-version 1 --no-deps", { cwd: tauriDir, maxBuffer: 64 << 20 }).toString(),
  ).target_directory;

  // Every third-party license, checked (no GPL or AGPL) and written to
  // licenses/, which the installer and the CLI zip both carry.
  const inventory = path.join(root, "licenses", "THIRD_PARTY_LICENSES.txt");
  fs.rmSync(inventory, { force: true });
  execFileSync(process.execPath, [path.join(root, "scripts", "licenses.mjs")], { stdio: "inherit", cwd: root });
  if (!fs.existsSync(inventory)) {
    console.error("licenses/THIRD_PARTY_LICENSES.txt was not written.");
    process.exit(1);
  }
  // Readback: libwebp keeps its notice below the crate root, so check that its
  // BSD text and patent grant really reached the file both bundles carry.
  const inventoryText = fs.readFileSync(inventory, "utf8");
  for (const needle of [
    "Redistribution and use in source and binary forms",
    "Copyright (c) 2010, Google Inc.",
    "Additional IP Rights Grant (Patents)",
    "Copyright (c) 2002-2020 Xiph.org Foundation",
  ]) {
    if (!inventoryText.includes(needle)) {
      console.error(`licenses/THIRD_PARTY_LICENSES.txt lacks the libwebp notice (missing: "${needle}").`);
      process.exit(1);
    }
  }

  // The command line first: the installer carries it in its cli folder.
  execSync("cargo build --release --locked -p zeroconverter-cli", { stdio: "inherit", cwd: tauriDir });
  const cliExe = path.join(target, "release", "zeroconverter.exe");
  const cliVersion = JSON.parse(execFileSync(cliExe, ["version", "--json"]).toString()).version;
  if (cliVersion !== version) {
    console.error(`zeroconverter.exe reports ${cliVersion}, the app is ${version}. Align the versions first.`);
    process.exit(1);
  }
  fs.copyFileSync(cliExe, path.join(tauriDir, "cli", "zeroconverter.exe"));

  // The PDF reader sits next to the app, where it is looked for and checked
  // before loading. Contributor builds work without it (PDF reading stays off).
  await stage();

  // The update is signed later, once the installer has its final bytes.
  const releaseConf = path.join(os.tmpdir(), "zeroconverter.release.conf.json");
  fs.writeFileSync(releaseConf, JSON.stringify({ bundle: { resources: { "pdfium/pdfium.dll": "pdfium.dll" } } }));
  execFileSync(process.execPath, [tauri, "build", "--bundles", "nsis", "--config", releaseConf, "--", "--locked"], {
    stdio: "inherit",
    cwd: root,
  });

  const nsis = path.join(target, "release", "bundle", "nsis");
  emptyOut();
  fs.copyFileSync(path.join(nsis, installer), path.join(out, installer));

  // The command line on its own, with the same license files as the installer
  // (LAME is linked in).
  const cliDir = path.join(out, cliName);
  fs.mkdirSync(path.join(cliDir, "licenses"), { recursive: true });
  fs.copyFileSync(cliExe, path.join(cliDir, "zeroconverter.exe"));
  fs.copyFileSync(path.join(root, "LICENSE"), path.join(cliDir, "LICENSE.txt"));
  fs.copyFileSync(path.join(root, "THIRD_PARTY_NOTICES.md"), path.join(cliDir, "THIRD_PARTY_NOTICES.md"));
  // Files only: licenses/notices/ is source for THIRD_PARTY_LICENSES.txt.
  for (const f of fs.readdirSync(path.join(root, "licenses"))) {
    if (!fs.statSync(path.join(root, "licenses", f)).isFile()) continue;
    fs.copyFileSync(path.join(root, "licenses", f), path.join(cliDir, "licenses", f));
  }
  const cliZip = path.join(out, `${cliName}.zip`);
  execFileSync("powershell", [
    "-NoProfile",
    "-Command",
    `Compress-Archive -Path '${cliDir}\\*' -DestinationPath '${cliZip}' -Force`,
  ]);
  fs.rmSync(cliDir, { recursive: true });
}

/** Why a signed installer must not be released, or null when it is fine. */
export function signatureProblem(s, expectedVersion = version) {
  if (s.type !== "Authenticode" || !s.subject) return "it has no embedded Windows signature";
  if (s.status !== "Valid") return `Windows says the signature is ${s.status}`;
  if (!/(^|,\s*)O="?SignPath Foundation"?(,|$)/.test(s.subject)) return `the publisher is ${s.subject}`;
  if (!s.timestamp) return "the signature has no timestamp, so it would expire with the certificate";
  if (s.product !== conf.productName) return `the product name is ${s.product}`;
  if (s.version !== expectedVersion) return `the version is ${s.version}, not ${expectedVersion}`;
  return null;
}

/** Stops unless Windows trusts the installer and SignPath Foundation signed it. */
function checkSigned(file) {
  const read = `$ErrorActionPreference='Stop'; $f=$env:ZC_FILE; $s=Get-AuthenticodeSignature -LiteralPath $f; $v=(Get-Item -LiteralPath $f).VersionInfo;
    @{ status="$($s.Status)"; type="$($s.SignatureType)"; subject=$s.SignerCertificate.Subject; timestamp=$s.TimeStamperCertificate.Subject; product="$($v.ProductName)".Trim(); version="$($v.ProductVersion)".Trim() } | ConvertTo-Json`;
  // PowerShell 7 puts its own modules on this path, which Windows PowerShell cannot load.
  const { PSModulePath, ...env } = process.env;
  const found = JSON.parse(execFileSync("powershell", ["-NoProfile", "-Command", read], { env: { ...env, ZC_FILE: path.resolve(file) } }).toString());
  const problem = path.basename(file) === installer ? signatureProblem(found) : `its name is not ${installer}`;
  if (problem) {
    console.error(`${path.basename(file)} cannot be released: ${problem}.`);
    process.exit(1);
  }
  console.log(`Windows signature OK: ${found.subject}`);
}

/** Signs the update and writes the files around the installer in release/. */
export function finish() {
  const exe = path.join(out, installer);
  const { TAURI_SIGNING_PRIVATE_KEY: key, ...env } = process.env;
  execFileSync(process.execPath, [tauri, "signer", "sign", fs.existsSync(key) ? "-f" : "-k", key, "--app-version", version, exe], {
    stdio: ["ignore", "ignore", "inherit"],
    env,
  });
  const sig = fs.readFileSync(`${exe}.sig`, "utf8").trim();
  const notes = process.env.RELEASE_NOTES ?? `See https://github.com/${repo}/releases/tag/v${version}`;
  const latest = {
    version,
    notes,
    pub_date: new Date().toISOString(),
    platforms: {
      "windows-x86_64": {
        signature: sig,
        url: `https://github.com/${repo}/releases/download/v${version}/${installer}`,
      },
    },
  };
  fs.writeFileSync(path.join(out, "latest.json"), JSON.stringify(latest, null, 2) + "\n");
  const sha = sha256(exe);
  fs.writeFileSync(
    path.join(out, "SHA256SUMS.txt"),
    `${sha}  ${installer}\n${sha256(path.join(out, `${cliName}.zip`))}  ${cliName}.zip\n`,
  );
  console.log(
    `\nv${version} ready in release/:\n  ${installer}\n  ${installer}.sig\n  latest.json\n  ${cliName}.zip\n  SHA256SUMS.txt\nSHA-256 ${sha}`,
  );
}

if (isMain(import.meta.url)) {
  const [mode, target] = process.argv.slice(2);
  if (mode === undefined) {
    needKey();
    await build();
    finish();
  } else if (mode === "--unsigned") {
    await build();
  } else if (mode === "--check-signed" && target) {
    checkSigned(target);
  } else if (mode === "--signed" && target) {
    needKey();
    checkSigned(path.join(target, installer));
    const files = [installer, `${cliName}.zip`].map((name) => [name, fs.readFileSync(path.join(target, name))]);
    emptyOut();
    for (const [name, bytes] of files) fs.writeFileSync(path.join(out, name), bytes);
    finish();
  } else {
    console.error("Usage: node scripts/release.mjs [--unsigned | --check-signed <installer> | --signed <folder>]");
    process.exit(1);
  }
}
