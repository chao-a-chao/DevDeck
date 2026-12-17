import fs from "fs";
import path from "path";
import { spawn, spawnSync } from "child_process";
import {
  archiveAndPurgeRelease,
  formatBytes,
  guardThresholds,
  loadConfig,
} from "./lib/artifact-engine.mjs";
import { printGuardSummary, printReleaseSummary } from "./artifacts.mjs";

function splitArgs(argv) {
  const wrapper = {
    noClean: false,
    keepReleaseCache: false,
    keepPdb: false,
    skipGuard: false,
    dryRunClean: false,
    isDebugBuild: false,
    noBundle: false,
  };
  const passThrough = [];

  for (const arg of argv) {
    if (arg === "--no-clean") {
      wrapper.noClean = true;
    } else if (arg === "--keep-release-cache") {
      wrapper.keepReleaseCache = true;
    } else if (arg === "--keep-pdb") {
      wrapper.keepPdb = true;
    } else if (arg === "--skip-guard") {
      wrapper.skipGuard = true;
    } else if (arg === "--dry-run-clean") {
      wrapper.dryRunClean = true;
    } else {
      if (arg === "--debug" || arg === "-d") wrapper.isDebugBuild = true;
      if (arg === "--no-bundle") wrapper.noBundle = true;
      passThrough.push(arg);
    }
  }
  return { wrapper, passThrough };
}

function resolvePlatformConfigArgs(rootDir) {
  // macOS needs its own bundle targets (.app/.dmg + icon.icns); merged over tauri.conf.json.
  if (process.platform !== "darwin") return [];
  const macConfig = path.join(rootDir, "src-tauri", "tauri.macos.conf.json");
  return fs.existsSync(macConfig) ? ["--config", macConfig] : [];
}

/**
 * Tauri's bundled `bundle_dmg.sh` relies on legacy `hdiutil`/AppleScript output that breaks on
 * newer macOS releases, so we build the `.app` via Tauri and wrap it into a compressed DMG ourselves.
 */
function createMacDmg(rootDir) {
  const tauriDir = path.join(rootDir, "src-tauri");
  const confPath = path.join(tauriDir, "tauri.conf.json");
  let productName = "DevDeck";
  let version = "0.0.0";
  try {
    const conf = JSON.parse(fs.readFileSync(confPath, "utf8"));
    if (conf.productName) productName = conf.productName;
    if (conf.version) version = conf.version;
  } catch (_) {}

  const appPath = path.join(tauriDir, "target", "release", "bundle", "macos", `${productName}.app`);
  if (!fs.existsSync(appPath)) {
    throw new Error(`未找到 .app 产物: ${appPath}`);
  }
  const arch = process.arch === "arm64" ? "aarch64" : "x64";
  const dmgDir = path.join(tauriDir, "target", "release", "bundle", "dmg");
  fs.mkdirSync(dmgDir, { recursive: true });
  const dmgPath = path.join(dmgDir, `${productName}_${version}_${arch}.dmg`);

  // Stage the .app together with an /Applications symlink so the mounted DMG shows the
  // standard drag-to-install layout instead of a lone app icon (users would otherwise run
  // the app straight from the read-only volume, where it never lands in /Applications).
  const stagingDir = path.join(tauriDir, "target", "release", "bundle", "dmg-staging");
  fs.rmSync(stagingDir, { recursive: true, force: true });
  fs.mkdirSync(stagingDir, { recursive: true });
  fs.cpSync(appPath, path.join(stagingDir, `${productName}.app`), {
    recursive: true,
    verbatimSymlinks: true,
  });
  fs.symlinkSync("/Applications", path.join(stagingDir, "Applications"));

  console.log(`[DevDeck Build] 生成 DMG: ${dmgPath}`);
  const res = spawnSync(
    "hdiutil",
    ["create", "-volname", productName, "-srcfolder", stagingDir, "-ov", "-format", "UDZO", dmgPath],
    { stdio: "inherit" }
  );
  fs.rmSync(stagingDir, { recursive: true, force: true });
  if (res.error) throw res.error;
  if (res.status !== 0) {
    throw new Error(`hdiutil create 失败 (exit=${res.status})`);
  }
  return dmgPath;
}

function runCargoTauriBuild(passThrough, cwd) {
  return new Promise((resolve, reject) => {
    const child = spawn("cargo", ["tauri", "build", ...passThrough], {
      cwd,
      stdio: "inherit",
      windowsHide: false,
    });
    child.on("error", reject);
    child.on("close", (code, signal) => {
      if (signal) resolve(1);
      else resolve(code === null ? 1 : code);
    });
  });
}

async function main() {
  const { wrapper, passThrough } = splitArgs(process.argv.slice(2));
  const config = loadConfig();
  const startMs = Date.now();

  const platformArgs = resolvePlatformConfigArgs(config.rootDir);
  const buildArgs = [...platformArgs, ...passThrough];
  console.log(
    `[DevDeck Build] 启动 cargo tauri build ${buildArgs.join(" ")}`.trim()
  );

  const exitCode = await runCargoTauriBuild(buildArgs, config.rootDir);
  const buildElapsedSec = ((Date.now() - startMs) / 1000).toFixed(1);

  if (exitCode !== 0) {
    console.error(
      `\n[DevDeck Build] 构建失败 (exit=${exitCode}, 耗时 ${buildElapsedSec}s)，已跳过清理并保留完整编译现场。`
    );
    process.exit(exitCode);
  }

  console.log(`\n[DevDeck Build] 构建成功 (耗时 ${buildElapsedSec}s)，开始执行构建后自动瘦身钩子...`);

  if (wrapper.noClean) {
    console.log("[DevDeck Build] 已指定 --no-clean，跳过归档与清理步骤。");
    return;
  }

  let totalReclaimed = 0;

  if (!wrapper.isDebugBuild) {
    if (process.platform === "darwin" && !wrapper.noBundle) {
      createMacDmg(config.rootDir);
    }

    const relRes = archiveAndPurgeRelease(config, {
      dryRun: wrapper.dryRunClean,
      archive: config.release.archiveOnBuild,
      purgeRelease: wrapper.keepReleaseCache
        ? false
        : config.release.purgeReleaseTargetAfterArchive,
      keepPdb: wrapper.keepPdb || config.release.archivePdb,
      noBundle: wrapper.noBundle,
    });
    printReleaseSummary(relRes);
    totalReclaimed += relRes.reclaimedBytes || 0;
  } else {
    console.log("[DevDeck Build] 检测到 --debug 构建模式，跳过 release 归档清理，转入开发态阈值巡检。");
  }

  if (!wrapper.skipGuard) {
    const guardRes = guardThresholds(config, {
      dryRun: wrapper.dryRunClean,
    });
    printGuardSummary(guardRes);
    totalReclaimed += guardRes.reclaimedBytes || 0;
  }

  console.log(
    `\n[DevDeck Build] 全流程完成！本次构建后共释放磁盘空间: ${formatBytes(totalReclaimed)}`
  );
}

main().catch((err) => {
  console.error(`\n[DevDeck Build] 构建后钩子异常: ${err.message || err}`);
  process.exit(1);
});
