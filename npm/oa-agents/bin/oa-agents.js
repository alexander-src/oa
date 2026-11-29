#!/usr/bin/env node
"use strict";

const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const REPO = "alexander-src/oa";
const PKG = require("../package.json");
const VERSION = process.env.OA_VERSION || `v${PKG.version}`;

function resolveAsset() {
  const plat = process.platform;
  const arch = process.arch;
  if (plat === "linux" && arch === "x64") {
    return { asset: "oa-linux-x86_64.tar.gz", bin: "oa", zip: false };
  }
  if (plat === "linux" && arch === "arm64") {
    return { asset: "oa-linux-aarch64.tar.gz", bin: "oa", zip: false };
  }
  if (plat === "darwin" && arch === "arm64") {
    return { asset: "oa-macos-arm64.tar.gz", bin: "oa", zip: false };
  }
  if (plat === "darwin" && arch === "x64") {
    return { asset: "oa-macos-x86_64.tar.gz", bin: "oa", zip: false };
  }
  if (plat === "win32" && arch === "x64") {
    return { asset: "oa-windows-x86_64.zip", bin: "oa.exe", zip: true };
  }
  throw new Error(
    `Unsupported platform ${plat}/${arch}. Build from source: cargo install --git https://github.com/${REPO}.git`
  );
}

async function fetchBuffer(url) {
  const resp = await fetch(url, {
    redirect: "follow",
    headers: { "User-Agent": `oa-agents/${PKG.version}` },
  });
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status} fetching ${url}`);
  }
  return Buffer.from(await resp.arrayBuffer());
}

function parseExpectedSha(sumsText, assetName) {
  for (const rawLine of sumsText.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    const m = line.match(/^([a-fA-F0-9]{64})\s+\*?(.+)$/);
    if (m && m[2].trim() === assetName) {
      return m[1].toLowerCase();
    }
  }
  return null;
}

async function ensureBinary() {
  const { asset, bin, zip } = resolveAsset();
  const cacheBase =
    process.env.OA_CACHE_DIR ||
    path.join(os.homedir(), ".cache", "oa-agents", VERSION, `${process.platform}-${process.arch}`);
  const binPath = path.join(cacheBase, bin);
  if (fs.existsSync(binPath)) {
    return binPath;
  }

  fs.mkdirSync(cacheBase, { recursive: true });
  const baseUrl =
    VERSION === "latest"
      ? `https://github.com/${REPO}/releases/latest/download`
      : `https://github.com/${REPO}/releases/download/${VERSION}`;

  const [archiveBuf, sumsBuf] = await Promise.all([
    fetchBuffer(`${baseUrl}/${asset}`),
    fetchBuffer(`${baseUrl}/SHA256SUMS.txt`),
  ]);

  const expected = parseExpectedSha(sumsBuf.toString("utf8"), asset);
  if (!expected) {
    throw new Error(`Checksum entry for ${asset} missing from SHA256SUMS.txt`);
  }
  const actual = crypto.createHash("sha256").update(archiveBuf).digest("hex");
  if (actual !== expected) {
    throw new Error(`SHA-256 mismatch for ${asset}: expected ${expected}, got ${actual}`);
  }

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "oa-agents-"));
  const archivePath = path.join(tmpDir, asset);
  try {
    fs.writeFileSync(archivePath, archiveBuf);
    let extract;
    if (zip) {
      extract = spawnSync(
        "powershell",
        [
          "-NoProfile",
          "-Command",
          `Expand-Archive -Force -Path '${archivePath.replace(/'/g, "''")}' -DestinationPath '${tmpDir.replace(/'/g, "''")}'`,
        ],
        { stdio: "inherit" }
      );
    } else {
      extract = spawnSync("tar", ["-xzf", archivePath, "-C", tmpDir], { stdio: "inherit" });
    }
    if (extract.status !== 0) {
      throw new Error(`Failed to extract ${asset} (exit ${extract.status})`);
    }
    const extractedBin = path.join(tmpDir, bin);
    if (!fs.existsSync(extractedBin)) {
      throw new Error(`Expected ${bin} inside ${asset}`);
    }
    fs.copyFileSync(extractedBin, binPath);
    if (!zip) {
      fs.chmodSync(binPath, 0o755);
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
  return binPath;
}

async function main() {
  try {
    const binPath = await ensureBinary();
    const res = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
    if (res.error) {
      throw res.error;
    }
    process.exit(res.status == null ? 1 : res.status);
  } catch (err) {
    console.error(`oa-agents error: ${err.message}`);
    process.exit(1);
  }
}

main();
