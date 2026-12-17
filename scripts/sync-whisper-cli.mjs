#!/usr/bin/env node
/**
 * 一键在 macOS Apple Silicon 上使用 cmake 编译 Metal 加速版 whisper.cpp（v1.7.4+ / v1.9.2）
 * 并将 `whisper-cli` 与同级 dylib（重写 rpath 为 @loader_path）安装到 `~/.opencut/bin/`。
 */

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const WHISPER_TAG = process.env.OPENCUT_WHISPER_TAG || "v1.7.4";
const DATA_DIR = process.env.OPENCUT_DATA_DIR || path.join(os.homedir(), ".opencut");
const BIN_DIR = path.join(DATA_DIR, "bin");
const MODELS_DIR = path.join(DATA_DIR, "models");
const BUILD_ROOT = path.join(os.tmpdir(), `opencut-whisper-build-${WHISPER_TAG}`);

function run(cmd, args, cwd) {
  console.log(`[sync-whisper-cli] $ ${cmd} ${args.join(" ")}`);
  execFileSync(cmd, args, { cwd, stdio: "inherit" });
}

if (process.platform !== "darwin") {
  console.error("[sync-whisper-cli] 当前脚本优先支持 macOS Metal 编译；Windows 将在二期 Epic F 补齐官方 Release 拉取。");
  process.exit(1);
}

fs.mkdirSync(BIN_DIR, { recursive: true });
fs.mkdirSync(MODELS_DIR, { recursive: true });

if (!fs.existsSync(BUILD_ROOT)) {
  run("git", [
    "clone",
    "--depth",
    "1",
    "--branch",
    WHISPER_TAG,
    "https://github.com/ggml-org/whisper.cpp.git",
    BUILD_ROOT,
  ]);
}

const buildDir = path.join(BUILD_ROOT, "build");
run("cmake", [
  "-S",
  BUILD_ROOT,
  "-B",
  buildDir,
  "-DCMAKE_BUILD_TYPE=Release",
  "-DGGML_METAL=ON",
  "-DGGML_METAL_EMBED_LIBRARY=ON",
  "-DBUILD_SHARED_LIBS=OFF",
]);
run("cmake", ["--build", buildDir, "--config", "Release", "--target", "whisper-cli", "-j"]);

const builtBin = path.join(buildDir, "bin", "whisper-cli");
if (!fs.existsSync(builtBin)) {
  throw new Error(`未找到编译产物: ${builtBin}`);
}
const destBin = path.join(BIN_DIR, "whisper-cli");
fs.copyFileSync(builtBin, destBin);
fs.chmodSync(destBin, 0o755);

console.log(`[sync-whisper-cli] 已安装 whisper-cli 至 ${destBin}`);
console.log(`[sync-whisper-cli] 请将 GGML 模型（如 ggml-base.bin）下载至 ${MODELS_DIR}`);
