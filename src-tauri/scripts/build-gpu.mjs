import { run } from "@tauri-apps/cli";
import { execFileSync } from "node:child_process";
import { copyFileSync, readdirSync, renameSync } from "node:fs";
import { homedir } from "node:os";
import { resolve } from "node:path";

const args = process.argv.slice(2);
const bundleOnly = args[0] === "--bundle-only";
if (bundleOnly) args.shift();
const linuxCuda = process.platform === "linux" && process.arch === "x64";
const features = linuxCuda ? ["--features", "cuda"] :
  process.platform === "win32" ? ["--features", "directml"] : [];

let finishAppImage;
if (linuxCuda && !args.includes("--no-bundle")) {
  const target = resolve("src-tauri", process.env.CARGO_TARGET_DIR || "target");
  const profile = args.includes("--debug") || args.includes("-d") ? "debug" : "release";
  const output = resolve(target, profile);
  const files = {};
  for (const provider of ["shared", "cuda"]) {
    const name = `libonnxruntime_providers_${provider}.so`;
    files[`/usr/bin/${name}`] = resolve(output, name);
  }
  const linux = { deb: { files }, rpm: { files } };
  const bundles = args.findIndex(arg => /^(--bundles|-b)(=|$)/.test(arg));
  if (bundles < 0 || args.slice(bundles).some(arg => /(?:^|[,=])appimage(?:,|$)/.test(arg))) {
    finishAppImage = () => {
      const dir = resolve(output, "bundle/appimage");
      const appDir = resolve(dir, "mcp-nano.AppDir");
      const images = readdirSync(dir).filter(name => name.endsWith(".AppImage"));
      if (images.length !== 1) throw new Error("Expected one Tauri AppImage");
      const image = resolve(dir, images[0]);
      const cache = process.env.XDG_CACHE_HOME || resolve(homedir(), ".cache");
      const plugin = resolve(cache, "tauri/linuxdeploy-plugin-appimage.AppImage");
      for (const [dest, source] of Object.entries(files)) {
        copyFileSync(source, resolve(appDir, `.${dest}`));
      }
      const staged = `${image}.gpu`;
      execFileSync(plugin, ["--appimage-extract-and-run", "--appdir", appDir], {
        stdio: "inherit",
        env: { ...process.env, ARCH: "x86_64", APPIMAGE_EXTRACT_AND_RUN: "1", OUTPUT: staged, LDAI_OUTPUT: staged },
      });
      renameSync(staged, image);
    };
  }
  args.unshift("--config", JSON.stringify({ bundle: { linux } }));
}

await run([bundleOnly ? "bundle" : "build", ...features, ...args], "npm run tauri:build:gpu");
finishAppImage?.();
