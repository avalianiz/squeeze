#!/usr/bin/env node
/**
 * Cross-platform entry for FFmpeg sidecar setup.
 * Windows → PowerShell script; macOS/Linux → bash script.
 */
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, "..");
const args = process.argv.slice(2);
const isWin = process.platform === "win32";

let result;
if (isWin) {
  const script = path.join(root, "scripts", "setup-ffmpeg.ps1");
  const psArgs = ["-ExecutionPolicy", "Bypass", "-File", script];
  if (args.includes("--build")) {
    // Windows builds cross-compile with mingw in Docker, like CI does.
    const build = path.join(root, "scripts", "ffmpeg", "docker-build.sh");
    result = spawnSync("bash", [build], { stdio: "inherit", cwd: root });
    if (result.error) {
      console.error("Building on Windows needs Git Bash and Docker Desktop: " + result.error.message);
    }
    process.exit(result.status ?? 1);
  }
  if (args.includes("--force") || args.includes("-Force")) {
    psArgs.push("-Force");
  }
  const tagIdx = args.indexOf("--tag");
  if (tagIdx !== -1 && args[tagIdx + 1]) {
    psArgs.push("-Tag", args[tagIdx + 1]);
  }
  result = spawnSync("powershell", psArgs, { stdio: "inherit", cwd: root });
} else {
  const script = path.join(root, "scripts", "setup-ffmpeg.sh");
  result = spawnSync("bash", [script, ...args], { stdio: "inherit", cwd: root });
}

process.exit(result.status ?? 1);
