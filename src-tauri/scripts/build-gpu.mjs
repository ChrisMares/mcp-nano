import { run } from "@tauri-apps/cli";
import { resolve } from "node:path";

const args = process.argv.slice(2);
const linuxCuda = process.platform === "linux" && process.arch === "x64";
const features = linuxCuda ? ["--features", "cuda"] :
  process.platform === "win32" ? ["--features", "directml"] : [];

if (linuxCuda && !args.includes("--no-bundle")) {
  const target = resolve("src-tauri", process.env.CARGO_TARGET_DIR || "target");
  const profile = args.includes("--debug") ? "debug" : "release";
  const files = {};
  for (const provider of ["shared", "cuda"]) {
    const name = `libonnxruntime_providers_${provider}.so`;
    files[`/usr/bin/${name}`] = resolve(target, profile, name);
  }
  const linux = { deb: { files }, rpm: { files }, appimage: { files } };
  args.unshift("--config", JSON.stringify({ bundle: { linux } }));
}

await run(["build", ...features, ...args], "npm run tauri:build:gpu");
