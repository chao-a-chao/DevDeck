import fs from "fs";
import path from "path";
import crypto from "crypto";
import { spawnSync } from "child_process";
import { fileURLToPath } from "url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
export const DEFAULT_ROOT = path.resolve(__dirname, "..", "..");
const DEFAULT_CONFIG_PATH = path.join(DEFAULT_ROOT, "scripts", "artifacts.config.json");

const MB = 1024 * 1024;
const GB = 1024 * 1024 * 1024;
const HOUR_MS = 60 * 60 * 1000;
const DAY_MS = 24 * HOUR_MS;
const IS_WIN = process.platform === "win32";
const IS_MAC = process.platform === "darwin";

export const DEFAULT_CONFIG = {
  version: 1,
  paths: {
    tauriDir: "src-tauri",
    targetDir: "src-tauri/target",
    distDir: "dist",
    releasesDir: "releases",
  },
  devSlim: {
    keepHashesPerBucket: 1,
    staleHashMaxAgeDays: 7,
    keepIncrementalSessionsPerCrate: 2,
    incrementalMaxAgeDays: 7,
    maxIncrementalTotalMB: 300,
    pruneTestArtifactsOlderThanHours: 24,
    keepTestHashesPerUnit: 1,
    pruneCheckOnlyOlderThanHours: 72,
  },
  thresholds: {
    debugSoftLimitMB: 1536,
    debugHardLimitMB: 2560,
    totalTargetHardLimitMB: 3072,
    autoPurgeStaleReleaseOnGuard: false,
    staleReleaseAgeDays: 3,
  },
  release: {
    archiveOnBuild: true,
    archiveStandaloneExe: true,
    archivePdb: false,
    purgeReleaseTargetAfterArchive: true,
  },
};

function isPlainObject(val) {
  return val !== null && typeof val === "object" && !Array.isArray(val);
}

function deepMerge(base, override) {
  const out = {};
  for (const key of Object.keys(base)) {
    out[key] = isPlainObject(base[key]) ? deepMerge(base[key], {}) : base[key];
  }
  if (!isPlainObject(override)) return out;
  for (const key of Object.keys(override)) {
    const val = override[key];
    if (val === undefined) continue;
    if (isPlainObject(val) && isPlainObject(out[key])) {
      out[key] = deepMerge(out[key], val);
    } else {
      out[key] = val;
    }
  }
  return out;
}

/**
 * Load policy configuration from `scripts/artifacts.config.json` with optional root & overrides.
 */
export function loadConfig(options = {}) {
  const rootDir = path.resolve(options.rootDir || DEFAULT_ROOT);
  const configPath = options.configPath || path.join(rootDir, "scripts", "artifacts.config.json");
  let fileCfg = {};
  if (fs.existsSync(configPath)) {
    try {
      fileCfg = JSON.parse(fs.readFileSync(configPath, "utf8"));
    } catch (err) {
      throw new Error(`解析配置文件失败 (${configPath}): ${err.message}`);
    }
  } else if (configPath !== DEFAULT_CONFIG_PATH && fs.existsSync(DEFAULT_CONFIG_PATH)) {
    // Fallback only when custom root has no config file
    fileCfg = {};
  }

  const merged = deepMerge(DEFAULT_CONFIG, fileCfg);
  const envOverrides = readEnvOverrides();
  const finalCfg = deepMerge(deepMerge(merged, envOverrides), options.overrides || {});

  finalCfg.rootDir = rootDir;
  finalCfg.resolved = {
    tauriDir: path.resolve(rootDir, finalCfg.paths.tauriDir),
    targetDir: path.resolve(rootDir, finalCfg.paths.targetDir),
    distDir: path.resolve(rootDir, finalCfg.paths.distDir),
    releasesDir: path.resolve(rootDir, finalCfg.paths.releasesDir),
  };
  return finalCfg;
}

function readEnvOverrides() {
  const overrides = { thresholds: {}, release: {}, devSlim: {} };
  const intEnv = (name) => {
    const raw = process.env[name];
    if (!raw) return undefined;
    const n = Number(raw);
    return Number.isFinite(n) && n >= 0 ? n : undefined;
  };
  const boolEnv = (name) => {
    const raw = process.env[name];
    if (raw === undefined || raw === "") return undefined;
    return raw === "1" || raw.toLowerCase() === "true";
  };

  const soft = intEnv("DEVDECK_DEBUG_SOFT_MB");
  if (soft !== undefined) overrides.thresholds.debugSoftLimitMB = soft;
  const hard = intEnv("DEVDECK_DEBUG_HARD_MB");
  if (hard !== undefined) overrides.thresholds.debugHardLimitMB = hard;
  const total = intEnv("DEVDECK_TARGET_HARD_MB");
  if (total !== undefined) overrides.thresholds.totalTargetHardLimitMB = total;
  const archivePdb = boolEnv("DEVDECK_ARCHIVE_PDB");
  if (archivePdb !== undefined) overrides.release.archivePdb = archivePdb;

  return overrides;
}

export function formatBytes(bytes) {
  const n = Number(bytes) || 0;
  if (n >= GB) return `${(n / GB).toFixed(2)} GB`;
  if (n >= MB) return `${(n / MB).toFixed(2)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${n} B`;
}

export function bytesToMB(bytes) {
  return Math.round(((Number(bytes) || 0) / MB) * 100) / 100;
}

/**
 * Safety guard ensuring candidate is strictly inside baseDir (blocks path traversal / root deletion).
 */
export function isSubPath(baseDir, candidate) {
  const rel = path.relative(path.resolve(baseDir), path.resolve(candidate));
  return Boolean(rel) && !rel.startsWith("..") && !path.isAbsolute(rel);
}

/**
 * Measure a directory recursively with NTFS hardlink deduplication using BigInt (dev, ino).
 * Compatible with Node v16+ (iterative stack, zero recursive readdir API).
 */
export function measureDirStats(rootPath, sharedSeenInodes = null) {
  const seenInodes = sharedSeenInodes || new Set();
  const stats = {
    exists: false,
    logicalBytes: 0,
    uniqueBytes: 0,
    hardlinkDupBytes: 0,
    fileCount: 0,
    dirCount: 0,
    extStats: Object.create(null),
  };

  if (!fs.existsSync(rootPath)) return stats;
  stats.exists = true;

  let rootSt;
  try {
    rootSt = fs.lstatSync(rootPath, { bigint: true });
  } catch (_) {
    return stats;
  }

  if (rootSt.isFile()) {
    recordFileStat(rootPath, rootSt, seenInodes, stats);
    return stats;
  }
  if (!rootSt.isDirectory()) return stats;

  const stack = [rootPath];
  while (stack.length > 0) {
    const cur = stack.pop();
    let entries;
    try {
      entries = fs.readdirSync(cur, { withFileTypes: true });
    } catch (_) {
      continue;
    }

    for (const entry of entries) {
      const full = path.join(cur, entry.name);
      if (entry.isSymbolicLink()) {
        continue;
      }
      if (entry.isDirectory()) {
        stats.dirCount += 1;
        stack.push(full);
      } else if (entry.isFile()) {
        try {
          const st = fs.lstatSync(full, { bigint: true });
          recordFileStat(full, st, seenInodes, stats);
        } catch (_) {
          // Ignore transient vanished/unreadable files
        }
      }
    }
  }
  return stats;
}

function recordFileStat(filePath, st, seenInodes, stats) {
  const size = Number(st.size);
  stats.fileCount += 1;
  stats.logicalBytes += size;

  let isDupHardlink = false;
  if (st.ino !== 0n && st.nlink > 1n) {
    const inodeKey = `${st.dev.toString()}:${st.ino.toString()}`;
    if (seenInodes.has(inodeKey)) {
      isDupHardlink = true;
    } else {
      seenInodes.add(inodeKey);
    }
  }

  if (isDupHardlink) {
    stats.hardlinkDupBytes += size;
  } else {
    stats.uniqueBytes += size;
  }

  const ext = path.extname(filePath).toLowerCase() || "(no ext)";
  if (!stats.extStats[ext]) {
    stats.extStats[ext] = { ext, count: 0, logicalBytes: 0, uniqueBytes: 0 };
  }
  stats.extStats[ext].count += 1;
  stats.extStats[ext].logicalBytes += size;
  if (!isDupHardlink) {
    stats.extStats[ext].uniqueBytes += size;
  }
}

/**
 * Extract 64-bit unsigned integer fields from Cargo fingerprint JSON as exact decimal strings
 * (avoids IEEE-754 precision loss for u64 hashes > Number.MAX_SAFE_INTEGER).
 */
export function parseFingerprintJson(rawText) {
  const extractU64 = (key) => {
    const re = new RegExp(`"${key}"\\s*:\\s*(\\d+)`);
    const m = rawText.match(re);
    return m ? m[1] : null;
  };

  let features = "";
  let compileKind = extractU64("compile_kind") || "0";
  try {
    const parsed = JSON.parse(rawText);
    if (typeof parsed.features === "string") {
      features = parsed.features;
    } else if (Array.isArray(parsed.features)) {
      features = JSON.stringify(parsed.features);
    }
    if (parsed.compile_kind !== undefined && parsed.compile_kind !== null) {
      compileKind = String(parsed.compile_kind);
    }
  } catch (_) {
    // Regex-extracted hashes still remain usable
  }

  const featuresDigest = crypto
    .createHash("sha1")
    .update(features)
    .digest("hex")
    .slice(0, 12);

  return {
    rustc: extractU64("rustc"),
    pathHash: extractU64("path"),
    profileHash: extractU64("profile"),
    targetHash: extractU64("target"),
    compileKind,
    features,
    featuresDigest,
  };
}

/**
 * Scan Cargo 1.100 `target/<profile>/build/<crate>/<hash>/{fingerprint,out}` build units.
 * Also reports whether the profile uses Cargo 1.100 layout or legacy `deps/` layout.
 */
export function scanBuildUnits(profileDir) {
  const buildDir = path.join(profileDir, "build");
  const depsDir = path.join(profileDir, "deps");
  const result = {
    layout: "none",
    units: [],
    emptyHashDirs: [],
    crateSummary: Object.create(null),
  };

  if (!fs.existsSync(profileDir)) return result;

  if (fs.existsSync(buildDir)) {
    let crateEntries = [];
    try {
      crateEntries = fs.readdirSync(buildDir, { withFileTypes: true });
    } catch (_) {
      crateEntries = [];
    }

    let sawNewLayout = false;
    for (const crateEntry of crateEntries) {
      if (!crateEntry.isDirectory()) continue;
      const crateName = crateEntry.name;
      const cratePath = path.join(buildDir, crateName);

      // Detect Cargo 1.100 nested `<crate>/<hash>/{fingerprint,out}` vs legacy `<crate>-<hash>/out`
      let subEntries = [];
      try {
        subEntries = fs.readdirSync(cratePath, { withFileTypes: true });
      } catch (_) {
        continue;
      }

      const isLegacyDirectOut =
        subEntries.some((e) => e.isDirectory() && e.name === "out") &&
        !subEntries.some((e) => e.isDirectory() && e.name === "fingerprint");
      if (isLegacyDirectOut && fs.existsSync(depsDir)) {
        continue;
      }

      for (const hashEntry of subEntries) {
        if (!hashEntry.isDirectory()) continue;
        const hash = hashEntry.name;
        const hashDir = path.join(cratePath, hash);
        const fpDir = path.join(hashDir, "fingerprint");
        const outDir = path.join(hashDir, "out");

        const hasFp = fs.existsSync(fpDir);
        const hasOut = fs.existsSync(outDir);
        if (hasFp || hasOut) {
          sawNewLayout = true;
        }

        const dirMeasure = measureDirStats(hashDir);
        if (dirMeasure.fileCount === 0) {
          sawNewLayout = true;
          result.emptyHashDirs.push({
            crateName,
            hash,
            dirPath: hashDir,
            bytes: 0,
          });
          continue;
        }

        if (!hasFp && !hasOut) continue;

        const unit = inspectSingleBuildUnit(crateName, hash, hashDir, fpDir, outDir, dirMeasure);
        result.units.push(unit);

        if (!result.crateSummary[crateName]) {
          result.crateSummary[crateName] = {
            crateName,
            hashCount: 0,
            logicalBytes: 0,
            uniqueBytes: 0,
          };
        }
        result.crateSummary[crateName].hashCount += 1;
        result.crateSummary[crateName].logicalBytes += unit.logicalBytes;
        result.crateSummary[crateName].uniqueBytes += unit.uniqueBytes;
      }
    }

    if (sawNewLayout) {
      result.layout = "cargo-1.100-build-dir";
    } else if (fs.existsSync(depsDir)) {
      result.layout = "legacy-deps";
    }
  } else if (fs.existsSync(depsDir)) {
    result.layout = "legacy-deps";
  }

  return result;
}

function inspectSingleBuildUnit(crateName, hash, hashDir, fpDir, outDir, dirMeasure) {
  let unitJsonName = null;
  let fpMeta = {
    rustc: null,
    pathHash: null,
    profileHash: null,
    targetHash: null,
    compileKind: "0",
    features: "",
    featuresDigest: "none",
  };
  let invokedMs = 0;

  if (fs.existsSync(fpDir)) {
    try {
      const fpFiles = fs.readdirSync(fpDir);
      const jsonFile = fpFiles.find((f) => f.endsWith(".json"));
      if (jsonFile) {
        unitJsonName = jsonFile;
        const jsonPath = path.join(fpDir, jsonFile);
        const raw = fs.readFileSync(jsonPath, "utf8");
        fpMeta = parseFingerprintJson(raw);
        try {
          invokedMs = Math.max(invokedMs, fs.statSync(jsonPath).mtimeMs);
        } catch (_) {}
      }
      const tsPath = path.join(fpDir, "invoked.timestamp");
      if (fs.existsSync(tsPath)) {
        try {
          invokedMs = fs.statSync(tsPath).mtimeMs;
        } catch (_) {}
      }
    } catch (_) {}
  }

  let outFiles = [];
  if (fs.existsSync(outDir)) {
    try {
      outFiles = fs.readdirSync(outDir);
    } catch (_) {
      outFiles = [];
    }
  }

  if (invokedMs === 0) {
    try {
      invokedMs = fs.statSync(hashDir).mtimeMs;
    } catch (_) {
      invokedMs = 0;
    }
  }

  const hasRlib = outFiles.some((f) => f.endsWith(".rlib"));
  const hasRmeta = outFiles.some((f) => f.endsWith(".rmeta"));
  // Windows binaries end with `.exe`; POSIX binaries (e.g. `devdeck`) have no extension.
  const hasExe = outFiles.some(
    (f) => f.endsWith(".exe") || (!f.includes(".") && !f.startsWith("."))
  );
  const hasDll = outFiles.some((f) => f.endsWith(".dll"));
  const hasStaticLib = outFiles.some(
    (f) => f.endsWith(".lib") && !f.endsWith(".dll.lib") && f !== "resource.lib"
  );

  const unitName = unitJsonName || "(unknown)";
  const isTestUnit = unitName.startsWith("test-");
  const isBuildScriptBuild = unitName.startsWith("build-script-");
  const isBuildScriptRun = unitName.startsWith("run-build-script-");
  const isLibUnit = unitName.startsWith("lib-");
  const isBinUnit = unitName.startsWith("bin-");
  const isCheckOnly =
    (isLibUnit && !hasRlib && hasRmeta) ||
    (isBinUnit && !hasExe && !hasRlib && dirMeasure.uniqueBytes < 256 * 1024);

  let mode = "other";
  if (isLibUnit) {
    mode = hasRlib ? "rlib" : hasRmeta ? "check" : hasDll ? "cdylib" : "other";
  } else if (isBinUnit) {
    mode = hasExe ? "bin" : "check";
  } else if (isTestUnit) {
    mode = hasExe ? "test-bin" : "test-check";
  } else if (isBuildScriptBuild) {
    mode = "build-script-bin";
  } else if (isBuildScriptRun) {
    mode = "build-script-run";
  }

  // Bucket key preserves coexisting versions (pathHash), build vs check (mode),
  // and host vs target / different feature sets (profileHash + targetHash + compileKind + featuresDigest).
  // For `run-build-script` where Cargo writes path=0 & profile=0, include hash so host/target outputs never collide.
  const bucketKey = isBuildScriptRun
    ? `${crateName}|${unitName}|run|${hash}`
    : [
        crateName,
        unitName,
        fpMeta.pathHash || "0",
        fpMeta.profileHash || "0",
        fpMeta.targetHash || "0",
        fpMeta.compileKind || "0",
        fpMeta.featuresDigest,
        mode,
      ].join("|");

  return {
    crateName,
    hash,
    dirPath: hashDir,
    unitJsonName,
    rustc: fpMeta.rustc,
    pathHash: fpMeta.pathHash,
    profileHash: fpMeta.profileHash,
    targetHash: fpMeta.targetHash,
    compileKind: fpMeta.compileKind,
    featuresDigest: fpMeta.featuresDigest,
    mode,
    bucketKey,
    hasRlib,
    hasRmeta,
    hasExe,
    hasStaticLib,
    isTestUnit,
    isBuildScriptBuild,
    isBuildScriptRun,
    isLibUnit,
    isBinUnit,
    isCheckOnly,
    invokedMs,
    logicalBytes: dirMeasure.logicalBytes,
    uniqueBytes: dirMeasure.uniqueBytes,
    fileCount: dirMeasure.fileCount,
  };
}

/**
 * Determine the active rustc toolchain hash from workspace units (preferring primary crate).
 */
export function detectActiveRustcHash(units, primaryCrateName = "devdeck") {
  const withRustc = units.filter((u) => Boolean(u.rustc));
  if (withRustc.length === 0) return null;

  const primary = withRustc
    .filter((u) => u.crateName === primaryCrateName)
    .sort((a, b) => b.invokedMs - a.invokedMs);
  if (primary.length > 0) return primary[0].rustc;

  const sorted = [...withRustc].sort((a, b) => b.invokedMs - a.invokedMs);
  return sorted[0].rustc;
}

/**
 * Scan `target/<profile>/incremental/` session directories.
 */
export function scanIncrementalDirs(profileDir) {
  const incDir = path.join(profileDir, "incremental");
  if (!fs.existsSync(incDir)) return [];

  let entries = [];
  try {
    entries = fs.readdirSync(incDir, { withFileTypes: true });
  } catch (_) {
    return [];
  }

  const sessions = [];
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    const dirPath = path.join(incDir, entry.name);
    const dashIdx = entry.name.lastIndexOf("-");
    const cratePrefix = dashIdx > 0 ? entry.name.slice(0, dashIdx) : entry.name;
    const measured = measureDirStats(dirPath);
    let mtimeMs = 0;
    try {
      mtimeMs = fs.statSync(dirPath).mtimeMs;
      // Inspect child session folders for the freshest timestamp
      for (const child of fs.readdirSync(dirPath, { withFileTypes: true })) {
        const st = fs.statSync(path.join(dirPath, child.name));
        if (st.mtimeMs > mtimeMs) mtimeMs = st.mtimeMs;
      }
    } catch (_) {}

    const isTestIncremental =
      cratePrefix.includes("integration") || cratePrefix.startsWith("test_");

    sessions.push({
      name: entry.name,
      cratePrefix,
      dirPath,
      mtimeMs,
      logicalBytes: measured.logicalBytes,
      uniqueBytes: measured.uniqueBytes,
      fileCount: measured.fileCount,
      isTestIncremental,
    });
  }

  return sessions.sort((a, b) => b.mtimeMs - a.mtimeMs);
}

/**
 * Check if any active cargo/rustc/link process is currently operating on this workspace
 * or if `.cargo-lock` is exclusively locked.
 */
export function checkCargoLockBusy(targetDir, options = {}) {
  if (options.force) {
    return { busy: false, reason: null };
  }

  // Test hook / sentinel file for deterministic offline testing
  const sentinelPath = path.join(targetDir, ".devdeck-test-lock");
  if (fs.existsSync(sentinelPath)) {
    return { busy: true, reason: `检测到活动构建锁哨兵文件 (${sentinelPath})` };
  }

  if (options.skipProcessProbe) {
    return { busy: false, reason: null };
  }

  if (process.platform === "win32" && fs.existsSync(targetDir)) {
    const workspaceHint = path.dirname(path.resolve(targetDir)).toLowerCase();
    const psScript = [
      `$hint = '${workspaceHint.replace(/'/g, "''")}'`,
      `$procs = Get-CimInstance Win32_Process -Filter "Name='cargo.exe' OR Name='rustc.exe' OR Name='link.exe'" -ErrorAction SilentlyContinue`,
      `$hits = @($procs | Where-Object { $_.CommandLine -and $_.CommandLine.ToLower().Contains($hint) })`,
      `if ($hits.Count -gt 0) { $hits | ForEach-Object { "$($_.Name)(PID:$($_.ProcessId))" } }`,
    ].join("; ");

    try {
      const res = spawnSync(
        "powershell.exe",
        ["-NoProfile", "-NonInteractive", "-Command", psScript],
        { encoding: "utf8", timeout: 3500, windowsHide: true }
      );
      const out = (res.stdout || "").trim();
      if (res.status === 0 && out.length > 0) {
        const list = out.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
        return {
          busy: true,
          reason: `检测到当前工作区存在运行中的编译进程: ${list.join(", ")}`,
        };
      }
    } catch (_) {
      // Fail open on probe timeout; individual file removals still handle EBUSY safely
    }
  }

  return { busy: false, reason: null };
}

/**
 * Safely delete a directory strictly confined under `guardBaseDir`.
 */
export function safeRemoveDir(dirPath, guardBaseDir, options = {}) {
  const { dryRun = false } = options;
  if (!isSubPath(guardBaseDir, dirPath)) {
    throw new Error(`安全拦截：拒绝删除越界路径 ${dirPath}（限定范围: ${guardBaseDir}）`);
  }
  if (!fs.existsSync(dirPath)) {
    return { removed: false, skippedLocked: false, bytes: 0, error: null };
  }

  const measured = measureDirStats(dirPath);
  if (dryRun) {
    return { removed: true, skippedLocked: false, bytes: measured.uniqueBytes, error: null };
  }

  try {
    fs.rmSync(dirPath, { recursive: true, force: true, maxRetries: 3, retryDelay: 80 });
    // Clean empty parent crate directory under `build/` if applicable
    const parentDir = path.dirname(dirPath);
    if (isSubPath(guardBaseDir, parentDir)) {
      try {
        const remaining = fs.readdirSync(parentDir);
        if (remaining.length === 0) {
          fs.rmdirSync(parentDir);
        }
      } catch (_) {}
    }
    return { removed: true, skippedLocked: false, bytes: measured.uniqueBytes, error: null };
  } catch (err) {
    const code = err && err.code;
    if (code === "EBUSY" || code === "EPERM" || code === "EACCES" || code === "ENOTEMPTY") {
      return {
        removed: false,
        skippedLocked: true,
        bytes: 0,
        error: `${code}: ${err.message}`,
      };
    }
    throw err;
  }
}

/**
 * Read-only comprehensive analysis of `src-tauri/target`, `dist`, and `releases`.
 */
export function analyzeArtifacts(config) {
  const { targetDir, distDir, releasesDir } = config.resolved;
  const globalSeen = new Set();

  const targetSummary = {
    exists: fs.existsSync(targetDir),
    path: targetDir,
    logicalBytes: 0,
    uniqueBytes: 0,
    hardlinkDupBytes: 0,
    fileCount: 0,
    profiles: {},
  };

  if (targetSummary.exists) {
    const topEntries = fs.readdirSync(targetDir, { withFileTypes: true });
    for (const entry of topEntries) {
      const full = path.join(targetDir, entry.name);
      if (entry.isDirectory()) {
        const profSeen = new Set();
        const profStats = measureDirStats(full, profSeen);
        // Merge into global seen set for accurate grand total
        for (const k of profSeen) globalSeen.add(k);

        const buildScan = scanBuildUnits(full);
        const incrementalSessions = scanIncrementalDirs(full);
        const incrementalBytes = incrementalSessions.reduce((acc, s) => acc + s.uniqueBytes, 0);

        const topExtensions = Object.values(profStats.extStats)
          .sort((a, b) => b.uniqueBytes - a.uniqueBytes)
          .slice(0, 10);

        const topCrates = Object.values(buildScan.crateSummary)
          .sort((a, b) => b.uniqueBytes - a.uniqueBytes)
          .slice(0, 12);

        const multiHashCrates = Object.values(buildScan.crateSummary).filter(
          (c) => c.hashCount > 1
        );
        const testUnits = buildScan.units.filter((u) => u.isTestUnit);
        const testUnitBytes = testUnits.reduce((acc, u) => acc + u.uniqueBytes, 0);
        const checkOnlyUnits = buildScan.units.filter((u) => u.isCheckOnly);
        const checkOnlyBytes = checkOnlyUnits.reduce((acc, u) => acc + u.uniqueBytes, 0);

        targetSummary.profiles[entry.name] = {
          name: entry.name,
          path: full,
          layout: buildScan.layout,
          logicalBytes: profStats.logicalBytes,
          uniqueBytes: profStats.uniqueBytes,
          hardlinkDupBytes: profStats.hardlinkDupBytes,
          fileCount: profStats.fileCount,
          unitCount: buildScan.units.length,
          emptyHashDirCount: buildScan.emptyHashDirs.length,
          multiHashCrateCount: multiHashCrates.length,
          testUnitCount: testUnits.length,
          testUnitBytes,
          checkOnlyUnitCount: checkOnlyUnits.length,
          checkOnlyBytes,
          incrementalSessionCount: incrementalSessions.length,
          incrementalBytes,
          activeRustcHash: detectActiveRustcHash(buildScan.units),
          topExtensions,
          topCrates,
        };
      }
    }

    const totalStats = measureDirStats(targetDir);
    targetSummary.logicalBytes = totalStats.logicalBytes;
    targetSummary.uniqueBytes = totalStats.uniqueBytes;
    targetSummary.hardlinkDupBytes = totalStats.hardlinkDupBytes;
    targetSummary.fileCount = totalStats.fileCount;
  }

  const distStats = measureDirStats(distDir);
  const releasesStats = measureDirStats(releasesDir);

  const debugBytes = targetSummary.profiles.debug ? targetSummary.profiles.debug.uniqueBytes : 0;
  const releaseBytes = targetSummary.profiles.release
    ? targetSummary.profiles.release.uniqueBytes
    : 0;
  const softLimitBytes = config.thresholds.debugSoftLimitMB * MB;
  const hardLimitBytes = config.thresholds.debugHardLimitMB * MB;
  const totalHardLimitBytes = config.thresholds.totalTargetHardLimitMB * MB;

  let healthStatus = "healthy";
  if (debugBytes > hardLimitBytes || targetSummary.uniqueBytes > totalHardLimitBytes) {
    healthStatus = "over-hard-limit";
  } else if (debugBytes > softLimitBytes) {
    healthStatus = "over-soft-limit";
  }

  return {
    generatedAt: new Date().toISOString(),
    rootDir: config.rootDir,
    target: targetSummary,
    dist: {
      path: distDir,
      exists: distStats.exists,
      uniqueBytes: distStats.uniqueBytes,
      fileCount: distStats.fileCount,
    },
    releases: {
      path: releasesDir,
      exists: releasesStats.exists,
      uniqueBytes: releasesStats.uniqueBytes,
      fileCount: releasesStats.fileCount,
      versions: listArchivedReleases(releasesDir),
    },
    thresholds: {
      debugBytes,
      releaseBytes,
      totalTargetBytes: targetSummary.uniqueBytes,
      debugSoftLimitBytes: softLimitBytes,
      debugHardLimitBytes: hardLimitBytes,
      totalTargetHardLimitBytes: totalHardLimitBytes,
      status: healthStatus,
    },
  };
}

/**
 * Tier 1: Hot-cache-preserving smart slim for `target/debug` (and `target/tmp`).
 * Strictly follows Atomic Unit-Directory Deletion Invariant (never deletes files inside live `out/`).
 */
export function slimDevArtifacts(config, options = {}) {
  const {
    dryRun = false,
    force = false,
    purgeTests = false,
    purgeCheckOnlyOlderThanHours = null,
    purgeAllIncremental = false,
    nowMs = Date.now(),
    skipProcessProbe = false,
  } = options;

  const { targetDir } = config.resolved;
  const debugDir = path.join(targetDir, "debug");

  const result = {
    mode: "dev-smart",
    dryRun,
    skippedDueToLock: false,
    lockReason: null,
    beforeBytes: 0,
    afterBytes: 0,
    reclaimedBytes: 0,
    actions: [],
    skippedLocked: [],
    preservedSummary: {
      activeUnitsKept: 0,
      incrementalSessionsKept: 0,
    },
  };

  if (!fs.existsSync(targetDir)) {
    return result;
  }

  const lock = checkCargoLockBusy(targetDir, { force, skipProcessProbe });
  if (lock.busy) {
    result.skippedDueToLock = true;
    result.lockReason = lock.reason;
    return result;
  }

  const beforeStats = measureDirStats(targetDir);
  result.beforeBytes = beforeStats.uniqueBytes;

  const planRemove = (dirPath, category, reason) => {
    const rmRes = safeRemoveDir(dirPath, targetDir, { dryRun });
    if (rmRes.removed) {
      result.actions.push({
        category,
        path: dirPath,
        bytes: rmRes.bytes,
        reason,
      });
      result.reclaimedBytes += rmRes.bytes;
    } else if (rmRes.skippedLocked) {
      result.skippedLocked.push({ path: dirPath, error: rmRes.error });
    }
  };

  // Step 1: Clean `target/tmp` leftovers
  const tmpDir = path.join(targetDir, "tmp");
  if (fs.existsSync(tmpDir)) {
    try {
      for (const entry of fs.readdirSync(tmpDir, { withFileTypes: true })) {
        const full = path.join(tmpDir, entry.name);
        if (entry.isDirectory()) {
          planRemove(full, "tmp", "清理 target/tmp 临时构建残余");
        }
      }
    } catch (_) {}
  }

  if (!fs.existsSync(debugDir)) {
    result.afterBytes = dryRun
      ? Math.max(0, result.beforeBytes - result.reclaimedBytes)
      : measureDirStats(targetDir).uniqueBytes;
    return result;
  }

  const scan = scanBuildUnits(debugDir);

  // Step 2: Empty hash directories
  for (const empty of scan.emptyHashDirs) {
    planRemove(empty.dirPath, "empty-dir", `空编译哈希目录 (${empty.crateName}/${empty.hash})`);
  }

  // Step 3: Build unit pruning (Cargo 1.100 build-dir layout)
  const activeRustc = detectActiveRustcHash(scan.units);
  const removedPaths = new Set();

  // 3a. Stale rustc toolchain units (100% dead after rustup update)
  for (const unit of scan.units) {
    if (activeRustc && unit.rustc && unit.rustc !== activeRustc) {
      planRemove(
        unit.dirPath,
        "stale-rustc",
        `过期 rustc 工具链产物 (${unit.crateName}/${unit.hash})`
      );
      removedPaths.add(unit.dirPath);
    }
  }

  // 3b. Group remaining units by BucketKey and keep latest N per bucket
  const remainingUnits = scan.units.filter((u) => !removedPaths.has(u.dirPath));
  const buckets = new Map();
  for (const unit of remainingUnits) {
    if (!buckets.has(unit.bucketKey)) buckets.set(unit.bucketKey, []);
    buckets.get(unit.bucketKey).push(unit);
  }

  const keepPerBucket = Math.max(1, config.devSlim.keepHashesPerBucket || 1);
  const keepTestPerUnit = Math.max(1, config.devSlim.keepTestHashesPerUnit || 1);
  const staleAgeMs = (config.devSlim.staleHashMaxAgeDays || 7) * DAY_MS;
  const testTtlMs = (config.devSlim.pruneTestArtifactsOlderThanHours || 24) * HOUR_MS;
  const checkTtlHours =
    purgeCheckOnlyOlderThanHours !== null
      ? purgeCheckOnlyOlderThanHours
      : config.devSlim.pruneCheckOnlyOlderThanHours || 72;
  const checkTtlMs = checkTtlHours * HOUR_MS;

  // Determine newest active build timestamp for relative staleness checks
  const newestDevdeckMs = remainingUnits
    .filter((u) => u.crateName === "devdeck" && !u.isTestUnit)
    .reduce((max, u) => Math.max(max, u.invokedMs), 0);

  for (const [, list] of buckets.entries()) {
    list.sort((a, b) => b.invokedMs - a.invokedMs);
    const first = list[0];
    const keepLimit = first.isTestUnit ? keepTestPerUnit : keepPerBucket;

    for (let i = 0; i < list.length; i += 1) {
      const u = list[i];
      const ageMs = Math.max(0, nowMs - u.invokedMs);

      if (i >= keepLimit) {
        planRemove(
          u.dirPath,
          "duplicate-bucket",
          `同分桶过期哈希 (${u.crateName}/${u.hash}, ${u.mode})`
        );
        removedPaths.add(u.dirPath);
        continue;
      }

      // Test units: purge immediately when requested, or if expired past TTL
      if (u.isTestUnit && (purgeTests || (u.invokedMs > 0 && ageMs > testTtlMs))) {
        planRemove(
          u.dirPath,
          "test-artifact",
          purgeTests
            ? `主动清理测试编译单元 (${u.crateName}/${u.unitJsonName})`
            : `过期测试编译单元 (${u.crateName}/${u.unitJsonName})`
        );
        removedPaths.add(u.dirPath);
        continue;
      }

      // Stale check-only (.rmeta) units past TTL (never removes .rlib build units!)
      if (u.isCheckOnly && u.invokedMs > 0 && ageMs > checkTtlMs) {
        planRemove(
          u.dirPath,
          "stale-check-rmeta",
          `过期 cargo-check 元数据单元 (${u.crateName}/${u.hash})`
        );
        removedPaths.add(u.dirPath);
        continue;
      }

      // Very old orphan profile/feature variants for non-primary build units
      if (
        !u.isBuildScriptRun &&
        u.invokedMs > 0 &&
        ageMs > staleAgeMs &&
        newestDevdeckMs > 0 &&
        newestDevdeckMs - u.invokedMs > staleAgeMs
      ) {
        planRemove(
          u.dirPath,
          "stale-age",
          `长期未命中过期编译单元 (${u.crateName}/${u.hash}, >${config.devSlim.staleHashMaxAgeDays}d)`
        );
        removedPaths.add(u.dirPath);
        continue;
      }

      result.preservedSummary.activeUnitsKept += 1;
    }
  }

  // Step 4: `debug/incremental/` session governance
  const incSessions = scanIncrementalDirs(debugDir);
  if (purgeAllIncremental) {
    for (const s of incSessions) {
      planRemove(s.dirPath, "incremental-purge", `阈值降压清空增量会话 (${s.name})`);
    }
  } else {
    const keepPerCrate = Math.max(1, config.devSlim.keepIncrementalSessionsPerCrate || 2);
    const incMaxAgeMs = (config.devSlim.incrementalMaxAgeDays || 7) * DAY_MS;
    const maxIncBytes = (config.devSlim.maxIncrementalTotalMB || 300) * MB;

    const byCrate = new Map();
    for (const s of incSessions) {
      if (!byCrate.has(s.cratePrefix)) byCrate.set(s.cratePrefix, []);
      byCrate.get(s.cratePrefix).push(s);
    }

    const surviving = [];
    for (const [, list] of byCrate.entries()) {
      list.sort((a, b) => b.mtimeMs - a.mtimeMs);
      for (let i = 0; i < list.length; i += 1) {
        const s = list[i];
        const ageMs = Math.max(0, nowMs - s.mtimeMs);

        if (purgeTests && s.isTestIncremental) {
          planRemove(s.dirPath, "test-incremental", `清理测试增量缓存 (${s.name})`);
          continue;
        }
        if (i >= keepPerCrate) {
          planRemove(
            s.dirPath,
            "incremental-excess",
            `超出单 crate 保留数的旧增量会话 (${s.name})`
          );
          continue;
        }
        if (s.mtimeMs > 0 && ageMs > incMaxAgeMs) {
          planRemove(
            s.dirPath,
            "incremental-expired",
            `过期增量会话 (${s.name}, >${config.devSlim.incrementalMaxAgeDays}d)`
          );
          continue;
        }
        surviving.push(s);
      }
    }

    // Cap total incremental size by evicting oldest surviving sessions first (always keep the single newest session)
    surviving.sort((a, b) => b.mtimeMs - a.mtimeMs);
    let runningIncBytes = surviving.reduce((acc, s) => acc + s.uniqueBytes, 0);
    for (let i = surviving.length - 1; i >= 1 && runningIncBytes > maxIncBytes; i -= 1) {
      const victim = surviving[i];
      planRemove(
        victim.dirPath,
        "incremental-cap",
        `增量缓存总容量超 ${config.devSlim.maxIncrementalTotalMB} MB 上限 (${victim.name})`
      );
      runningIncBytes -= victim.uniqueBytes;
      surviving.splice(i, 1);
    }
    result.preservedSummary.incrementalSessionsKept = surviving.length;
  }

  result.afterBytes = dryRun
    ? Math.max(0, result.beforeBytes - result.reclaimedBytes)
    : measureDirStats(targetDir).uniqueBytes;
  return result;
}

/**
 * Tier 2: Adaptive capacity threshold guard (4-stage escalation ladder).
 * Stops immediately once debug & total target sizes drop below configured thresholds.
 */
export function guardThresholds(config, options = {}) {
  const {
    dryRun = false,
    force = false,
    nowMs = Date.now(),
    skipProcessProbe = false,
  } = options;

  const { targetDir } = config.resolved;
  const debugDir = path.join(targetDir, "debug");
  const releaseDir = path.join(targetDir, "release");

  const softBytes = config.thresholds.debugSoftLimitMB * MB;
  const hardBytes = config.thresholds.debugHardLimitMB * MB;
  const totalHardBytes = config.thresholds.totalTargetHardLimitMB * MB;

  const measureCurrent = (simulatedReclaimedDebug = 0, simulatedReclaimedRelease = 0) => {
    const debugRaw = measureDirStats(debugDir).uniqueBytes;
    const totalRaw = measureDirStats(targetDir).uniqueBytes;
    if (dryRun) {
      return {
        debugBytes: Math.max(0, debugRaw - simulatedReclaimedDebug),
        totalBytes: Math.max(
          0,
          totalRaw - simulatedReclaimedDebug - simulatedReclaimedRelease
        ),
      };
    }
    return { debugBytes: debugRaw, totalBytes: totalRaw };
  };

  const initial = measureCurrent();
  const report = {
    mode: "threshold-guard",
    dryRun,
    triggered: false,
    skippedDueToLock: false,
    lockReason: null,
    beforeDebugBytes: initial.debugBytes,
    beforeTotalBytes: initial.totalBytes,
    afterDebugBytes: initial.debugBytes,
    afterTotalBytes: initial.totalBytes,
    reclaimedBytes: 0,
    stagesExecuted: [],
    warnings: [],
    actions: [],
  };

  if (initial.debugBytes <= softBytes && initial.totalBytes <= totalHardBytes) {
    return report;
  }

  const lock = checkCargoLockBusy(targetDir, { force, skipProcessProbe });
  if (lock.busy) {
    report.skippedDueToLock = true;
    report.lockReason = lock.reason;
    return report;
  }

  report.triggered = true;
  let simDebugReclaimed = 0;
  let simReleaseReclaimed = 0;
  const seenActionPaths = new Set();

  const recordStage = (stageName, stageRes) => {
    const uniqueActions = stageRes.actions.filter((a) => !seenActionPaths.has(a.path));
    let stageBytes = 0;
    for (const a of uniqueActions) {
      seenActionPaths.add(a.path);
      report.actions.push(a);
      stageBytes += a.bytes;
    }
    simDebugReclaimed += stageBytes;
    report.reclaimedBytes += stageBytes;
    report.stagesExecuted.push({
      stage: stageName,
      reclaimedBytes: stageBytes,
      actionCount: uniqueActions.length,
    });
  };

  // Stage 1: Standard Tier 1 dev-smart slim
  const s1 = slimDevArtifacts(config, {
    dryRun,
    force: true,
    nowMs,
    skipProcessProbe: true,
  });
  recordStage("stage-1-dev-smart", s1);

  let cur = measureCurrent(simDebugReclaimed, simReleaseReclaimed);

  // Stage 2: Still over soft limit -> purge test artifacts & check-only units older than 12h
  if (cur.debugBytes > softBytes || cur.totalBytes > totalHardBytes) {
    const s2 = slimDevArtifacts(config, {
      dryRun,
      force: true,
      purgeTests: true,
      purgeCheckOnlyOlderThanHours: 12,
      nowMs,
      skipProcessProbe: true,
    });
    recordStage("stage-2-tests-and-stale-check", s2);
    cur = measureCurrent(simDebugReclaimed, simReleaseReclaimed);
  }

  // Stage 3: Still over hard limit -> purge all debug/incremental (keeps all 250+ dep .rlib hot!)
  if (cur.debugBytes > hardBytes || cur.totalBytes > totalHardBytes) {
    const s3 = slimDevArtifacts(config, {
      dryRun,
      force: true,
      purgeTests: true,
      purgeCheckOnlyOlderThanHours: 1,
      purgeAllIncremental: true,
      nowMs,
      skipProcessProbe: true,
    });
    recordStage("stage-3-purge-incremental", s3);
    cur = measureCurrent(simDebugReclaimed, simReleaseReclaimed);
  }

  // Stage 4: Total target still over hard limit and stale target/release exists
  if (cur.totalBytes > totalHardBytes && fs.existsSync(releaseDir)) {
    const relStats = measureDirStats(releaseDir);
    let relMtime = 0;
    try {
      relMtime = fs.statSync(releaseDir).mtimeMs;
    } catch (_) {}
    const relAgeMs = Math.max(0, nowMs - relMtime);
    const staleRelMs = (config.thresholds.staleReleaseAgeDays || 3) * DAY_MS;

    if (config.thresholds.autoPurgeStaleReleaseOnGuard && relAgeMs >= staleRelMs) {
      const rmRes = safeRemoveDir(releaseDir, targetDir, { dryRun });
      if (rmRes.removed) {
        simReleaseReclaimed += rmRes.bytes;
        report.reclaimedBytes += rmRes.bytes;
        report.actions.push({
          category: "stale-release",
          path: releaseDir,
          bytes: rmRes.bytes,
          reason: `总容量超硬阈值且 target/release 已滞留 >${config.thresholds.staleReleaseAgeDays} 天`,
        });
        report.stagesExecuted.push({
          stage: "stage-4-stale-release",
          reclaimedBytes: rmRes.bytes,
          actionCount: 1,
        });
      }
    } else if (relStats.uniqueBytes > 0) {
      report.warnings.push(
        `target/release 当前滞留 ${formatBytes(relStats.uniqueBytes)}，导致总容量超限 (${formatBytes(
          cur.totalBytes
        )} > ${formatBytes(totalHardBytes)})；建议执行 "npm run artifacts:clean-release" 归档并清空。`
      );
    }
    cur = measureCurrent(simDebugReclaimed, simReleaseReclaimed);
  }

  report.afterDebugBytes = cur.debugBytes;
  report.afterTotalBytes = cur.totalBytes;
  return report;
}

export function sha256File(filePath) {
  const hash = crypto.createHash("sha256");
  const fd = fs.openSync(filePath, "r");
  const buf = Buffer.allocUnsafe(1024 * 1024);
  try {
    let bytesRead = 0;
    while ((bytesRead = fs.readSync(fd, buf, 0, buf.length, null)) > 0) {
      hash.update(bytesRead === buf.length ? buf : buf.subarray(0, bytesRead));
    }
  } finally {
    fs.closeSync(fd);
  }
  return hash.digest("hex");
}

function readAppMetadata(config) {
  let productName = "DevDeck";
  let version = "0.0.0";
  let binName = "devdeck";

  const tauriConfPath = path.join(config.resolved.tauriDir, "tauri.conf.json");
  if (fs.existsSync(tauriConfPath)) {
    try {
      const conf = JSON.parse(fs.readFileSync(tauriConfPath, "utf8"));
      if (conf.productName) productName = conf.productName;
      if (conf.version) version = conf.version;
    } catch (_) {}
  }

  const pkgJsonPath = path.join(config.rootDir, "package.json");
  if (version === "0.0.0" && fs.existsSync(pkgJsonPath)) {
    try {
      const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, "utf8"));
      if (pkg.version) version = pkg.version;
    } catch (_) {}
  }

  const cargoTomlPath = path.join(config.resolved.tauriDir, "Cargo.toml");
  if (fs.existsSync(cargoTomlPath)) {
    try {
      const toml = fs.readFileSync(cargoTomlPath, "utf8");
      const m = toml.match(/\[\[bin\]\][\s\S]*?name\s*=\s*"([^"]+)"/);
      if (m) binName = m[1];
    } catch (_) {}
  }

  return { productName, version, binName };
}

function detectRustcVersionString() {
  try {
    const res = spawnSync("rustc", ["--version"], {
      encoding: "utf8",
      timeout: 3000,
      windowsHide: true,
    });
    if (res.status === 0) return (res.stdout || "").trim();
  } catch (_) {}
  return "unknown";
}

export function listArchivedReleases(releasesDir) {
  if (!fs.existsSync(releasesDir)) return [];
  try {
    const entries = fs.readdirSync(releasesDir, { withFileTypes: true });
    const results = [];

    // 1. Flat latest release placed directly inside `releases/`
    const topFiles = entries.filter(
      (e) => e.isFile() && !e.name.startsWith(".devdeck-stage-")
    );
    const hasFlatRelease = topFiles.some(
      (e) =>
        e.name === "release-manifest.json" ||
        e.name.endsWith(".exe") ||
        e.name.endsWith(".msi") ||
        e.name.endsWith(".dmg")
    );
    if (hasFlatRelease) {
      let version = null;
      const manifestPath = path.join(releasesDir, "release-manifest.json");
      if (fs.existsSync(manifestPath)) {
        try {
          const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
          if (manifest && manifest.version) version = String(manifest.version);
        } catch (_) {}
      }
      let flatBytes = 0;
      let latestMtimeMs = 0;
      for (const f of topFiles) {
        try {
          const st = fs.statSync(path.join(releasesDir, f.name));
          flatBytes += st.size;
          if (st.mtimeMs > latestMtimeMs) latestMtimeMs = st.mtimeMs;
        } catch (_) {}
      }
      results.push({
        name: version ? `v${version}` : "latest",
        version,
        path: releasesDir,
        mtimeMs: latestMtimeMs,
        uniqueBytes: flatBytes,
        fileCount: topFiles.length,
        flat: true,
      });
    }

    // 2. Any legacy subdirectories left over from previous folder-based builds
    const legacyDirs = entries
      .filter((e) => e.isDirectory())
      .map((e) => {
        const full = path.join(releasesDir, e.name);
        const st = fs.statSync(full);
        const m = measureDirStats(full);
        return {
          name: e.name,
          version: null,
          path: full,
          mtimeMs: st.mtimeMs,
          uniqueBytes: m.uniqueBytes,
          fileCount: m.fileCount,
          flat: false,
        };
      })
      .sort((a, b) => b.mtimeMs - a.mtimeMs || b.name.localeCompare(a.name));

    return [...results, ...legacyDirs];
  } catch (_) {
    return [];
  }
}

/**
 * Tier 3: Locate, archive directly into `releases/` (latest-only, no subfolders),
 * dual-verify SHA-256 of release deliverables, then deeply purge `target/release`.
 * Zero-data-loss guarantee: if ANY required deliverable is missing or hash check fails,
 * NEVER touches existing `releases/` contents or deletes `target/release`.
 */
export function archiveAndPurgeRelease(config, options = {}) {
  const {
    dryRun = false,
    archive = config.release.archiveOnBuild,
    purgeRelease = config.release.purgeReleaseTargetAfterArchive,
    keepPdb = config.release.archivePdb,
    noBundle = false,
    force = false,
    useCargoClean = true,
    skipProcessProbe = false,
    now = new Date(),
  } = options;

  const { targetDir, tauriDir, releasesDir, distDir } = config.resolved;
  const releaseDir = path.join(targetDir, "release");

  if (!fs.existsSync(releaseDir)) {
    return {
      ok: true,
      skipped: true,
      reason: "target/release 目录不存在，无需归档或清理",
      archivedDir: null,
      latestDir: null,
      deliverables: [],
      beforeReleaseBytes: 0,
      afterReleaseBytes: 0,
      reclaimedBytes: 0,
      rotatedReleases: [],
    };
  }

  const lock = checkCargoLockBusy(targetDir, { force, skipProcessProbe });
  if (lock.busy) {
    throw new Error(`放弃释放 target/release：${lock.reason}`);
  }

  const beforeReleaseBytes = measureDirStats(releaseDir).uniqueBytes;
  const meta = readAppMetadata(config);
  const candidates = [];

  // 1. Standalone binary (required only when archiving). Windows: `devdeck.exe`, macOS/Linux: `devdeck`.
  const binExt = IS_WIN ? ".exe" : "";
  const exePath = path.join(releaseDir, `${meta.binName}${binExt}`);
  if (archive && config.release.archiveStandaloneExe) {
    if (!fs.existsSync(exePath)) {
      throw new Error(`未找到主程序成品 ${exePath}，已中止清理以保护现场`);
    }
    const sz = fs.statSync(exePath).size;
    if (sz <= 0) {
      throw new Error(`主程序成品异常（0 字节）：${exePath}`);
    }
    candidates.push({
      kind: IS_WIN ? "standalone-exe" : "standalone-bin",
      src: exePath,
      filename: `${meta.binName}${binExt}`,
      size: sz,
    });
  }

  // 2. Bundle installers (required when bundling is active).
  // Windows: NSIS `.exe` / MSI `.msi`; macOS: DMG `.dmg` (the `.app` bundle is inside the DMG).
  const bundleDir = path.join(releaseDir, "bundle");
  const bundleFiles = [];
  const bundleTargets = IS_MAC
    ? [{ sub: "dmg", exts: [".dmg"] }]
    : IS_WIN
      ? [
          { sub: "nsis", exts: [".exe"] },
          { sub: "msi", exts: [".msi"] },
        ]
      : [{ sub: "appimage", exts: [".AppImage"] }, { sub: "deb", exts: [".deb"] }];
  if (fs.existsSync(bundleDir)) {
    for (const target of bundleTargets) {
      const subDir = path.join(bundleDir, target.sub);
      if (!fs.existsSync(subDir)) continue;
      for (const entry of fs.readdirSync(subDir, { withFileTypes: true })) {
        if (!entry.isFile()) continue;
        if (target.exts.some((ext) => entry.name.endsWith(ext))) {
          const full = path.join(subDir, entry.name);
          const sz = fs.statSync(full).size;
          if (sz > 0) {
            bundleFiles.push({
              kind: `installer-${target.sub}`,
              src: full,
              filename: entry.name,
              size: sz,
            });
          }
        }
      }
    }
  }

  if (archive && !noBundle && bundleFiles.length === 0) {
    const hint = IS_MAC ? ".dmg" : IS_WIN ? ".exe/.msi" : ".AppImage/.deb";
    throw new Error(
      `未在 ${bundleDir} 找到安装包成品（${hint}），已中止清理以保护现场（若使用 --no-bundle 请同时传入 --no-bundle）`
    );
  }
  for (const bf of bundleFiles) candidates.push(bf);

  // 3. Optional PDB symbols (Windows only)
  if (keepPdb && IS_WIN) {
    const pdbPath = path.join(releaseDir, `${meta.binName}.pdb`);
    if (fs.existsSync(pdbPath) && fs.statSync(pdbPath).size > 0) {
      candidates.push({
        kind: "debug-symbols",
        src: pdbPath,
        filename: `${meta.binName}.pdb`,
        size: fs.statSync(pdbPath).size,
      });
    }
  }

  let archivedDir = null;
  const latestDir = null;
  const archivedDeliverables = [];
  const rotatedReleases = [];

  if (archive) {
    archivedDir = releasesDir;
    const expectedNames = new Set([
      ...candidates.map((c) => c.filename),
      "SHA256SUMS.txt",
      "release-manifest.json",
    ]);

    const hashedCandidates = candidates.map((item) => {
      const srcHash = sha256File(item.src);
      const dstPath = path.join(releasesDir, item.filename);
      archivedDeliverables.push({
        kind: item.kind,
        filename: item.filename,
        sizeBytes: item.size,
        sha256: srcHash,
        archivedPath: dstPath,
      });
      return { ...item, srcHash, dstPath };
    });

    const sha256Lines =
      archivedDeliverables.map((d) => `${d.sha256}  ${d.filename}`).join("\n") + "\n";

    const distStats = measureDirStats(distDir);
    const manifest = {
      productName: meta.productName,
      version: meta.version,
      archivedAt: now.toISOString(),
      rustcVersion: detectRustcVersionString(),
      frontendDistBytes: distStats.uniqueBytes,
      beforeReleaseTargetBytes: beforeReleaseBytes,
      purgedReleaseTarget: Boolean(purgeRelease),
      deliverables: archivedDeliverables.map((d) => ({
        kind: d.kind,
        filename: d.filename,
        sizeBytes: d.sizeBytes,
        sha256: d.sha256,
      })),
    };

    if (dryRun) {
      if (fs.existsSync(releasesDir)) {
        for (const entry of fs.readdirSync(releasesDir, { withFileTypes: true })) {
          if (!entry.isDirectory() && expectedNames.has(entry.name)) continue;
          const full = path.join(releasesDir, entry.name);
          const measured = measureDirStats(full);
          rotatedReleases.push({ name: entry.name, path: full, bytes: measured.uniqueBytes });
        }
      }
    } else {
      fs.mkdirSync(releasesDir, { recursive: true });
      const stagePrefix = `.devdeck-stage-${process.pid}-${Date.now()}-`;
      const staged = [];

      try {
        // Stage & SHA-256 verify all deliverables directly in `releases/` before touching existing files
        for (const item of hashedCandidates) {
          const tmpPath = path.join(releasesDir, `${stagePrefix}${item.filename}`);
          fs.copyFileSync(item.src, tmpPath);
          staged.push({ tmpPath, finalPath: item.dstPath, filename: item.filename });

          const dstHash = sha256File(tmpPath);
          if (dstHash !== item.srcHash) {
            throw new Error(
              `归档 SHA-256 校验失败 (${item.filename}: src=${item.srcHash} != dst=${dstHash})，已中止清理`
            );
          }
        }

        const shaTmp = path.join(releasesDir, `${stagePrefix}SHA256SUMS.txt`);
        fs.writeFileSync(shaTmp, sha256Lines, "utf8");
        staged.push({
          tmpPath: shaTmp,
          finalPath: path.join(releasesDir, "SHA256SUMS.txt"),
          filename: "SHA256SUMS.txt",
        });

        const manifestTmp = path.join(releasesDir, `${stagePrefix}release-manifest.json`);
        fs.writeFileSync(manifestTmp, JSON.stringify(manifest, null, 2) + "\n", "utf8");
        staged.push({
          tmpPath: manifestTmp,
          finalPath: path.join(releasesDir, "release-manifest.json"),
          filename: "release-manifest.json",
        });

        // Commit verified files atomically directly into `releases/`
        for (const s of staged) {
          try {
            fs.renameSync(s.tmpPath, s.finalPath);
          } catch (err) {
            const code = err && err.code;
            if (code === "EBUSY" || code === "EPERM" || code === "EACCES") {
              throw new Error(
                `无法覆盖 ${s.finalPath}（文件可能正在运行，请先退出 DevDeck 后重试）: ${err.message}`
              );
            }
            throw err;
          }
        }
      } catch (err) {
        // Clean up any leftover staged temp files; leave `target/release` completely untouched
        for (const s of staged) {
          try {
            if (fs.existsSync(s.tmpPath)) fs.rmSync(s.tmpPath, { force: true });
          } catch (_) {}
        }
        throw err;
      }

      // Remove all legacy subfolders (e.g. `latest/`, `v*`) and outdated files so only latest remains
      for (const entry of fs.readdirSync(releasesDir, { withFileTypes: true })) {
        if (!entry.isDirectory() && expectedNames.has(entry.name)) continue;
        const full = path.join(releasesDir, entry.name);
        if (!isSubPath(releasesDir, full)) continue;

        if (entry.isDirectory()) {
          const rmRes = safeRemoveDir(full, releasesDir, { dryRun: false });
          if (rmRes.removed) {
            rotatedReleases.push({ name: entry.name, path: full, bytes: rmRes.bytes });
          }
        } else {
          const measured = measureDirStats(full);
          try {
            fs.rmSync(full, { force: true, maxRetries: 3, retryDelay: 80 });
            rotatedReleases.push({ name: entry.name, path: full, bytes: measured.uniqueBytes });
          } catch (_) {}
        }
      }
    }
  }

  // Purge `target/release` ONLY after archive + SHA-256 verification passed!
  let purged = false;
  if (purgeRelease) {
    if (!dryRun) {
      const manifestPath = path.join(tauriDir, "Cargo.toml");
      if (useCargoClean && fs.existsSync(manifestPath)) {
        const res = spawnSync(
          "cargo",
          ["clean", "--manifest-path", manifestPath, "--release"],
          { encoding: "utf8", windowsHide: true }
        );
        if (res.status !== 0 && fs.existsSync(releaseDir)) {
          // Fallback to direct safe removal if cargo clean couldn't remove leftovers
          safeRemoveDir(releaseDir, targetDir, { dryRun: false });
        }
      }
      // Remove any residual files/dirs under target/release
      if (fs.existsSync(releaseDir)) {
        safeRemoveDir(releaseDir, targetDir, { dryRun: false });
      }
    }
    purged = true;
  }

  const afterReleaseBytes = dryRun
    ? purged
      ? 0
      : beforeReleaseBytes
    : measureDirStats(releaseDir).uniqueBytes;

  return {
    ok: true,
    skipped: false,
    dryRun,
    archivedDir,
    latestDir,
    deliverables: archivedDeliverables,
    purged,
    beforeReleaseBytes,
    afterReleaseBytes,
    reclaimedBytes: Math.max(0, beforeReleaseBytes - afterReleaseBytes),
    rotatedReleases,
  };
}

/**
 * Full clean of `src-tauri/target` and `dist/` (preserves `releases/` archive!).
 */
export function cleanAllArtifacts(config, options = {}) {
  const { dryRun = false, force = false, useCargoClean = true, skipProcessProbe = false } = options;
  const { targetDir, tauriDir, distDir } = config.resolved;

  const lock = checkCargoLockBusy(targetDir, { force, skipProcessProbe });
  if (lock.busy) {
    throw new Error(`无法执行全量清理：${lock.reason}`);
  }

  const beforeTargetBytes = measureDirStats(targetDir).uniqueBytes;
  const beforeDistBytes = measureDirStats(distDir).uniqueBytes;

  if (!dryRun) {
    const manifestPath = path.join(tauriDir, "Cargo.toml");
    if (useCargoClean && fs.existsSync(manifestPath) && fs.existsSync(targetDir)) {
      spawnSync("cargo", ["clean", "--manifest-path", manifestPath], {
        encoding: "utf8",
        windowsHide: true,
      });
    }
    if (fs.existsSync(targetDir)) {
      fs.rmSync(targetDir, { recursive: true, force: true, maxRetries: 3, retryDelay: 80 });
    }
    if (fs.existsSync(distDir)) {
      fs.rmSync(distDir, { recursive: true, force: true, maxRetries: 3, retryDelay: 80 });
    }
  }

  const afterTargetBytes = dryRun ? 0 : measureDirStats(targetDir).uniqueBytes;
  const afterDistBytes = dryRun ? 0 : measureDirStats(distDir).uniqueBytes;

  return {
    dryRun,
    beforeTargetBytes,
    beforeDistBytes,
    afterTargetBytes,
    afterDistBytes,
    reclaimedBytes:
      Math.max(0, beforeTargetBytes - afterTargetBytes) +
      Math.max(0, beforeDistBytes - afterDistBytes),
  };
}
