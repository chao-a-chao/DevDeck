import assert from "assert";
import fs from "fs";
import os from "os";
import path from "path";
import {
  analyzeArtifacts,
  archiveAndPurgeRelease,
  cleanAllArtifacts,
  guardThresholds,
  loadConfig,
  measureDirStats,
  parseFingerprintJson,
  safeRemoveDir,
  sha256File,
  slimDevArtifacts,
} from "./lib/artifact-engine.mjs";

const HOUR_MS = 60 * 60 * 1000;
const DAY_MS = 24 * HOUR_MS;
const IS_WIN = process.platform === "win32";
const BIN_NAME = IS_WIN ? "devdeck.exe" : "devdeck";
const INSTALLER_SUBDIR = IS_WIN ? "nsis" : "dmg";
const INSTALLER_NAME = IS_WIN ? "DevDeck_1.0.0_x64-setup.exe" : "DevDeck_1.0.0_aarch64.dmg";

function makeTempWorkspace() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "devdeck-artifacts-test-"));
  fs.mkdirSync(path.join(root, "src-tauri", "target", "debug", "build"), { recursive: true });
  fs.mkdirSync(path.join(root, "src-tauri", "target", "debug", "incremental"), { recursive: true });
  fs.mkdirSync(path.join(root, "dist"), { recursive: true });
  fs.writeFileSync(
    path.join(root, "src-tauri", "tauri.conf.json"),
    JSON.stringify({ productName: "DevDeck", version: "1.0.0" }),
    "utf8"
  );
  fs.writeFileSync(
    path.join(root, "src-tauri", "Cargo.toml"),
    `[package]\nname = "devdeck"\nversion = "1.0.0"\n[[bin]]\nname = "devdeck"\npath = "src/main.rs"\n`,
    "utf8"
  );
  return root;
}

function writeSizedFile(filePath, sizeBytes, mtimeMs = Date.now(), fillChar = "A") {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  fs.writeFileSync(filePath, Buffer.alloc(sizeBytes, fillChar));
  const dt = new Date(mtimeMs);
  fs.utimesSync(filePath, dt, dt);
}

function createBuildUnit(profileDir, opts) {
  const {
    crateName,
    hash,
    unitJsonName = `lib-${crateName}.json`,
    rustc = "11991369547787020153",
    pathHash = "11962721335529582049",
    profileHash = "14791542413509211492",
    targetHash = "12079305173176943989",
    compileKind = 0,
    features = '["default"]',
    outFiles = [{ name: `lib${crateName}-${hash}.rlib`, bytes: 200 * 1024 }],
    invokedMs = Date.now(),
  } = opts;

  const hashDir = path.join(profileDir, "build", crateName, hash);
  const fpDir = path.join(hashDir, "fingerprint");
  const outDir = path.join(hashDir, "out");
  fs.mkdirSync(fpDir, { recursive: true });
  fs.mkdirSync(outDir, { recursive: true });

  // Raw JSON preserves exact 64-bit unsigned ints just like Cargo 1.100 writes them
  const rawJson = `{"rustc":${rustc},"features":${JSON.stringify(
    features
  )},"target":${targetHash},"profile":${profileHash},"path":${pathHash},"compile_kind":${compileKind}}`;
  const jsonPath = path.join(fpDir, unitJsonName);
  fs.writeFileSync(jsonPath, rawJson, "utf8");

  const tsPath = path.join(fpDir, "invoked.timestamp");
  fs.writeFileSync(tsPath, "ts", "utf8");
  const dt = new Date(invokedMs);
  fs.utimesSync(jsonPath, dt, dt);
  fs.utimesSync(tsPath, dt, dt);

  for (const f of outFiles) {
    writeSizedFile(path.join(outDir, f.name), f.bytes, invokedMs, f.fill || "X");
  }
  return hashDir;
}

function createIncrementalDir(profileDir, name, sizeBytes, mtimeMs) {
  const dir = path.join(profileDir, "incremental", name, "s-session-01");
  writeSizedFile(path.join(dir, "dep-graph.bin"), sizeBytes, mtimeMs, "I");
  const parent = path.join(profileDir, "incremental", name);
  const dt = new Date(mtimeMs);
  fs.utimesSync(dir, dt, dt);
  fs.utimesSync(parent, dt, dt);
  return parent;
}

const tests = [];
function test(name, fn) {
  tests.push({ name, fn });
}

// 1. u64 hash precision preservation (> Number.MAX_SAFE_INTEGER)
test("1. u64 fingerprint hashes preserve full 64-bit precision without float collision", () => {
  const a = parseFingerprintJson(
    '{"rustc":11991369547787020153,"path":11962721335529582049,"profile":14791542413509211492,"target":12079305173176943989,"compile_kind":0,"features":"[]"}'
  );
  const b = parseFingerprintJson(
    '{"rustc":11991369547787020153,"path":11962721335529582050,"profile":14791542413509211492,"target":12079305173176943989,"compile_kind":0,"features":"[]"}'
  );
  // As IEEE-754 floats, 11962721335529582049 === 11962721335529582050, but our string extractor preserves them!
  assert.strictEqual(a.pathHash, "11962721335529582049");
  assert.strictEqual(b.pathHash, "11962721335529582050");
  assert.notStrictEqual(a.pathHash, b.pathHash);
});

// 2. NTFS hardlink deduplication
test("2. NTFS hardlink deduplication distinguishes logical vs unique physical bytes", () => {
  const root = makeTempWorkspace();
  try {
    const debugDir = path.join(root, "src-tauri", "target", "debug");
    const unitOut = path.join(debugDir, "build", "devdeck", "d321458500950320", "out");
    const origExe = path.join(unitOut, "devdeck.exe");
    const linkExe = path.join(debugDir, "devdeck.exe");
    writeSizedFile(origExe, 512 * 1024);
    fs.linkSync(origExe, linkExe);

    const stats = measureDirStats(debugDir);
    assert.strictEqual(stats.logicalBytes, 1024 * 1024);
    assert.strictEqual(stats.uniqueBytes, 512 * 1024);
    assert.strictEqual(stats.hardlinkDupBytes, 512 * 1024);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// 3. Stale rustc toolchain sweep & empty hash dirs
test("3. Stale rustc toolchain hashes and empty hash dirs are swept safely", () => {
  const root = makeTempWorkspace();
  try {
    const debugDir = path.join(root, "src-tauri", "target", "debug");
    const now = Date.now();
    const keepDevdeck = createBuildUnit(debugDir, {
      crateName: "devdeck",
      hash: "aaaa1111aaaa1111",
      unitJsonName: "bin-devdeck.json",
      rustc: "9999999999999999999",
      outFiles: [{ name: "devdeck.exe", bytes: 100 * 1024 }],
      invokedMs: now,
    });
    const staleRustc = createBuildUnit(debugDir, {
      crateName: "serde",
      hash: "bbbb2222bbbb2222",
      rustc: "1111111111111111111",
      outFiles: [{ name: "libserde-bbbb2222bbbb2222.rlib", bytes: 300 * 1024 }],
      invokedMs: now - 1000,
    });
    const emptyDir = path.join(debugDir, "build", "devdeck", "cccc3333cccc3333");
    fs.mkdirSync(emptyDir, { recursive: true });

    const cfg = loadConfig({ rootDir: root });
    const res = slimDevArtifacts(cfg, { nowMs: now, skipProcessProbe: true });

    assert.strictEqual(fs.existsSync(keepDevdeck), true, "active rustc unit must remain");
    assert.strictEqual(fs.existsSync(staleRustc), false, "stale rustc unit must be removed");
    assert.strictEqual(fs.existsSync(emptyDir), false, "empty hash dir must be removed");
    assert.ok(res.reclaimedBytes >= 300 * 1024);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// 4. Coexisting multi-version crates + build(.rlib) vs check(.rmeta) + host vs target preserved
test("4. Preserves coexisting crate versions, build(.rlib) vs check(.rmeta), host vs target, and run-build-script", () => {
  const root = makeTempWorkspace();
  try {
    const debugDir = path.join(root, "src-tauri", "target", "debug");
    const now = Date.now();

    // Active devdeck marker
    createBuildUnit(debugDir, {
      crateName: "devdeck",
      hash: "1111111111111111",
      unitJsonName: "bin-devdeck.json",
      outFiles: [{ name: "devdeck.exe", bytes: 50 * 1024 }],
      invokedMs: now,
    });

    // windows 0.58 build (.rlib) — older than check! Must STILL be preserved!
    const win058Rlib = createBuildUnit(debugDir, {
      crateName: "windows",
      hash: "2ebb06abb5d81d17",
      pathHash: "11962721335529582049",
      profileHash: "14791542413509211492",
      outFiles: [
        { name: "libwindows-2ebb06abb5d81d17.rlib", bytes: 200 * 1024 },
        { name: "libwindows-2ebb06abb5d81d17.rmeta", bytes: 50 * 1024 },
      ],
      invokedMs: now - 2 * HOUR_MS,
    });
    // windows 0.58 check (.rmeta only) — newer
    const win058Check = createBuildUnit(debugDir, {
      crateName: "windows",
      hash: "3b5b38b50eaa89be",
      pathHash: "11962721335529582049",
      profileHash: "13104062791340576523",
      outFiles: [{ name: "libwindows-3b5b38b50eaa89be.rmeta", bytes: 50 * 1024 }],
      invokedMs: now - 10 * 60 * 1000,
    });
    // windows 0.62 build (.rlib) — different pathHash
    const win062Rlib = createBuildUnit(debugDir, {
      crateName: "windows",
      hash: "3eede362ff605f51",
      pathHash: "14442975951053071729",
      profileHash: "1964528355580757922",
      outFiles: [{ name: "libwindows-3eede362ff605f51.rlib", bytes: 250 * 1024 }],
      invokedMs: now - 2 * HOUR_MS,
    });
    // tauri-utils target vs host + two run-build-script outputs
    const tuTarget = createBuildUnit(debugDir, {
      crateName: "tauri-utils",
      hash: "02dfde8e2df12003",
      unitJsonName: "lib-tauri_utils.json",
      pathHash: "353340203895176876",
      profileHash: "6762893710254927585",
      outFiles: [{ name: "libtauri_utils-02dfde8e2df12003.rlib", bytes: 150 * 1024 }],
      invokedMs: now - HOUR_MS,
    });
    const tuHost = createBuildUnit(debugDir, {
      crateName: "tauri-utils",
      hash: "7ad73834cf122f48",
      unitJsonName: "lib-tauri_utils.json",
      pathHash: "353340203895176876",
      profileHash: "10582264831375862475",
      outFiles: [{ name: "libtauri_utils-7ad73834cf122f48.rlib", bytes: 120 * 1024 }],
      invokedMs: now - HOUR_MS,
    });
    const tuRunA = createBuildUnit(debugDir, {
      crateName: "tauri-utils",
      hash: "02a3f449db9766e7",
      unitJsonName: "run-build-script-build-script-build.json",
      pathHash: "0",
      profileHash: "0",
      outFiles: [{ name: "output", bytes: 1024 }],
      invokedMs: now - HOUR_MS,
    });
    const tuRunB = createBuildUnit(debugDir, {
      crateName: "tauri-utils",
      hash: "151878daaf650a93",
      unitJsonName: "run-build-script-build-script-build.json",
      pathHash: "0",
      profileHash: "0",
      outFiles: [{ name: "output", bytes: 1024 }],
      invokedMs: now - HOUR_MS,
    });

    // Duplicate same-bucket older hash for windows 0.58 build -> SHOULD be pruned!
    const win058DupOld = createBuildUnit(debugDir, {
      crateName: "windows",
      hash: "000000000000old1",
      pathHash: "11962721335529582049",
      profileHash: "14791542413509211492",
      outFiles: [{ name: "libwindows-000000000000old1.rlib", bytes: 200 * 1024 }],
      invokedMs: now - 5 * HOUR_MS,
    });

    const cfg = loadConfig({ rootDir: root });
    const res = slimDevArtifacts(cfg, { nowMs: now, skipProcessProbe: true });

    assert.strictEqual(fs.existsSync(win058Rlib), true, "windows 0.58 rlib hot cache must remain");
    assert.strictEqual(fs.existsSync(win058Check), true, "fresh windows 0.58 check must remain");
    assert.strictEqual(fs.existsSync(win062Rlib), true, "windows 0.62 rlib must remain");
    assert.strictEqual(fs.existsSync(tuTarget), true, "tauri-utils target must remain");
    assert.strictEqual(fs.existsSync(tuHost), true, "tauri-utils host must remain");
    assert.strictEqual(fs.existsSync(tuRunA), true, "run-build-script A must remain");
    assert.strictEqual(fs.existsSync(tuRunB), true, "run-build-script B must remain");
    assert.strictEqual(fs.existsSync(win058DupOld), false, "same-bucket older dup must be pruned");
    // Atomic unit-directory deletion invariant: all files inside kept live unit `out/` remain untouched
    assert.strictEqual(
      fs.existsSync(path.join(win058Rlib, "out", "libwindows-2ebb06abb5d81d17.rlib")),
      true
    );
    assert.strictEqual(res.actions.length, 1);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// 5. Test artifact TTL & incremental session governance
test("5. Prunes expired test units and enforces incremental session retention + total cap", () => {
  const root = makeTempWorkspace();
  try {
    const debugDir = path.join(root, "src-tauri", "target", "debug");
    const now = Date.now();

    const oldTest = createBuildUnit(debugDir, {
      crateName: "devdeck",
      hash: "a7131c727593833b",
      unitJsonName: "test-integration-test-job_integration.json",
      outFiles: [{ name: "job_integration.exe", bytes: 250 * 1024 }],
      invokedMs: now - 48 * HOUR_MS,
    });
    const freshTest = createBuildUnit(debugDir, {
      crateName: "devdeck",
      hash: "2a62338d724ab76f",
      unitJsonName: "test-lib-devdeck_lib.json",
      outFiles: [{ name: "devdeck_lib.exe", bytes: 250 * 1024 }],
      invokedMs: now - 2 * HOUR_MS,
    });

    // 3 incremental sessions for devdeck_lib (keep=2)
    const inc1 = createIncrementalDir(debugDir, "devdeck_lib-aaa", 400 * 1024, now - 10 * 60 * 1000);
    const inc2 = createIncrementalDir(debugDir, "devdeck_lib-bbb", 400 * 1024, now - 30 * 60 * 1000);
    const inc3 = createIncrementalDir(debugDir, "devdeck_lib-ccc", 400 * 1024, now - 60 * 60 * 1000);

    const cfg = loadConfig({
      rootDir: root,
      overrides: { devSlim: { keepIncrementalSessionsPerCrate: 2, maxIncrementalTotalMB: 50 } },
    });
    slimDevArtifacts(cfg, { nowMs: now, skipProcessProbe: true });

    assert.strictEqual(fs.existsSync(oldTest), false, "expired test unit must be pruned");
    assert.strictEqual(fs.existsSync(freshTest), true, "fresh test unit must remain");
    assert.strictEqual(fs.existsSync(inc1), true, "newest incremental session must remain");
    assert.strictEqual(fs.existsSync(inc2), true, "2nd newest incremental session must remain");
    assert.strictEqual(fs.existsSync(inc3), false, "3rd excess incremental session must be pruned");
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// 6. Adaptive 4-stage threshold guard stops as soon as size drops below limits
test("6. Threshold guard escalates step-by-step and halts immediately once below limit", () => {
  const root = makeTempWorkspace();
  try {
    const debugDir = path.join(root, "src-tauri", "target", "debug");
    const now = Date.now();

    // Hot lib (1 MB) - should NEVER be deleted even under hard pressure
    const hotLib = createBuildUnit(debugDir, {
      crateName: "windows",
      hash: "hotlib0000000001",
      outFiles: [{ name: "libwindows-hotlib0000000001.rlib", bytes: 1024 * 1024 }],
      invokedMs: now,
    });
    // Fresh test artifact (2 MB) -> removed in Stage 2
    const testUnit = createBuildUnit(debugDir, {
      crateName: "devdeck",
      hash: "test000000000001",
      unitJsonName: "test-lib-devdeck_lib.json",
      outFiles: [{ name: "devdeck_lib.exe", bytes: 2 * 1024 * 1024 }],
      invokedMs: now - 10 * 60 * 1000,
    });
    // Fresh incremental session (1 MB) -> must survive if Stage 2 already brings debug under soft limit!
    const incFresh = createIncrementalDir(debugDir, "devdeck_lib-fresh", 1024 * 1024, now - 60 * 1000);

    // Total debug = 4 MB. Set softLimit = 2.5 MB, hardLimit = 3.5 MB.
    // Stage 1 frees 0 -> Stage 2 frees 2 MB testUnit -> remaining 2 MB <= 2.5 MB -> MUST NOT run Stage 3!
    const cfg = loadConfig({
      rootDir: root,
      overrides: {
        thresholds: {
          debugSoftLimitMB: 2.5,
          debugHardLimitMB: 3.5,
          totalTargetHardLimitMB: 10,
        },
      },
    });

    const guardRes = guardThresholds(cfg, { nowMs: now, skipProcessProbe: true });
    assert.strictEqual(guardRes.triggered, true);
    assert.strictEqual(fs.existsSync(hotLib), true, "hot dep .rlib must survive");
    assert.strictEqual(fs.existsSync(testUnit), false, "Stage 2 must purge test unit");
    assert.strictEqual(
      fs.existsSync(incFresh),
      true,
      "Stage 3 must NOT run once Stage 2 brings usage under soft limit"
    );
    assert.strictEqual(
      guardRes.stagesExecuted.some((s) => s.stage === "stage-3-purge-incremental"),
      false
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// 7. Flat latest-only release output directly in releases/, SHA-256 verification, and legacy cleanup
test("7. Release output places latest directly in releases/ without subfolders and cleans old artifacts", () => {
  const root = makeTempWorkspace();
  try {
    const releaseDir = path.join(root, "src-tauri", "target", "release");
    const releasesDir = path.join(root, "releases");

    // Pre-create legacy subfolders AND an outdated flat installer to ensure all old items are purged
    const oldSub1 = path.join(releasesDir, "v0.9.0-20260101-100000");
    const oldLatest = path.join(releasesDir, "latest");
    const oldFlatSetup = path.join(releasesDir, "DevDeck_0.9.0_x64-setup.exe");
    const oldFlatExe = path.join(releasesDir, "devdeck.exe");
    writeSizedFile(path.join(oldSub1, "devdeck.exe"), 4096, Date.now() - 20 * DAY_MS, "1");
    writeSizedFile(path.join(oldLatest, "devdeck.exe"), 4096, Date.now() - 10 * DAY_MS, "2");
    writeSizedFile(oldFlatSetup, 4096, Date.now() - 5 * DAY_MS, "3");
    writeSizedFile(oldFlatExe, 4096, Date.now() - 5 * DAY_MS, "4");

    // Create synthetic release deliverables + heavy intermediate build/ cache
    const exePath = path.join(releaseDir, BIN_NAME);
    const setupPath = path.join(releaseDir, "bundle", INSTALLER_SUBDIR, INSTALLER_NAME);
    const heavyCache = path.join(releaseDir, "build", "windows", "abcd", "out", "libwindows.rlib");
    writeSizedFile(exePath, 64 * 1024, Date.now(), "E");
    writeSizedFile(setupPath, 128 * 1024, Date.now(), "S");
    writeSizedFile(heavyCache, 2 * 1024 * 1024, Date.now(), "C");

    const expectedExeHash = sha256File(exePath);
    const expectedSetupHash = sha256File(setupPath);

    const cfg = loadConfig({ rootDir: root });

    const res = archiveAndPurgeRelease(cfg, {
      useCargoClean: false,
      skipProcessProbe: true,
    });

    assert.strictEqual(res.ok, true);
    assert.strictEqual(res.purged, true);
    assert.strictEqual(res.archivedDir, releasesDir, "deliverables must go directly into releases/");
    assert.strictEqual(res.latestDir, null, "must not create a latest/ subfolder");
    assert.strictEqual(fs.existsSync(releaseDir), false, "target/release must be deeply purged");

    assert.ok(fs.existsSync(path.join(releasesDir, BIN_NAME)));
    assert.ok(fs.existsSync(path.join(releasesDir, INSTALLER_NAME)));
    assert.ok(fs.existsSync(path.join(releasesDir, "SHA256SUMS.txt")));
    assert.ok(fs.existsSync(path.join(releasesDir, "release-manifest.json")));
    assert.strictEqual(sha256File(path.join(releasesDir, BIN_NAME)), expectedExeHash);
    assert.strictEqual(
      sha256File(path.join(releasesDir, INSTALLER_NAME)),
      expectedSetupHash
    );

    // Must have ZERO subdirectories and ZERO old-version files left in releases/
    const entries = fs.readdirSync(releasesDir, { withFileTypes: true });
    assert.strictEqual(
      entries.some((e) => e.isDirectory()),
      false,
      "releases/ must not contain any subdirectories"
    );
    assert.deepStrictEqual(
      entries.map((e) => e.name).sort(),
      [INSTALLER_NAME, "SHA256SUMS.txt", BIN_NAME, "release-manifest.json"].sort()
    );
    assert.strictEqual(fs.existsSync(oldSub1), false, "legacy version dir must be removed");
    assert.strictEqual(fs.existsSync(oldLatest), false, "legacy latest dir must be removed");
    assert.strictEqual(fs.existsSync(oldFlatSetup), false, "old flat installer must be removed");
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// 8. Missing deliverable aborts cleanly WITHOUT deleting target/release or existing releases/
test("8. Missing installer aborts release purge and leaves target/release and previous releases/ untouched", () => {
  const root = makeTempWorkspace();
  try {
    const releaseDir = path.join(root, "src-tauri", "target", "release");
    const prevReleaseExe = path.join(root, "releases", BIN_NAME);
    writeSizedFile(prevReleaseExe, 16 * 1024, Date.now(), "P");
    const prevHash = sha256File(prevReleaseExe);
    writeSizedFile(path.join(releaseDir, BIN_NAME), 32 * 1024);
    // Intentionally omit the bundle installer

    const cfg = loadConfig({ rootDir: root });
    assert.throws(
      () =>
        archiveAndPurgeRelease(cfg, {
          useCargoClean: false,
          skipProcessProbe: true,
        }),
      /未在.*找到安装包成品/
    );
    assert.strictEqual(
      fs.existsSync(path.join(releaseDir, BIN_NAME)),
      true,
      "target/release must NOT be touched when deliverable verification fails"
    );
    assert.strictEqual(
      sha256File(prevReleaseExe),
      prevHash,
      "previous releases/ deliverable must remain untouched when verification fails"
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// 9. Dry-run zero mutations & lock-guard skip
test("9. Dry-run makes zero mutations and active lock sentinel safely skips cleanup", () => {
  const root = makeTempWorkspace();
  try {
    const targetDir = path.join(root, "src-tauri", "target");
    const debugDir = path.join(targetDir, "debug");
    const now = Date.now();
    const staleUnit = createBuildUnit(debugDir, {
      crateName: "devdeck",
      hash: "stale00000000001",
      unitJsonName: "test-lib-devdeck_lib.json",
      outFiles: [{ name: "test.exe", bytes: 128 * 1024 }],
      invokedMs: now - 72 * HOUR_MS,
    });

    const cfg = loadConfig({ rootDir: root });

    // Dry-run reports reclamation without deleting anything
    const dryRes = slimDevArtifacts(cfg, { dryRun: true, nowMs: now, skipProcessProbe: true });
    assert.ok(dryRes.reclaimedBytes >= 128 * 1024);
    assert.strictEqual(fs.existsSync(staleUnit), true, "dry-run must NOT delete any file");

    // Active lock sentinel blocks deletion cleanly
    fs.writeFileSync(path.join(targetDir, ".devdeck-test-lock"), "locked");
    const lockedRes = slimDevArtifacts(cfg, { dryRun: false, nowMs: now, skipProcessProbe: true });
    assert.strictEqual(lockedRes.skippedDueToLock, true);
    assert.strictEqual(fs.existsSync(staleUnit), true, "lock guard must prevent deletion");
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// 10. Path-traversal guard & cleanAll preserves releases/
test("10. Path-traversal guard blocks out-of-bounds deletion and cleanAll preserves releases/", () => {
  const root = makeTempWorkspace();
  try {
    const targetDir = path.join(root, "src-tauri", "target");
    const releaseArchive = path.join(root, "releases", "devdeck.exe");
    writeSizedFile(releaseArchive, 16 * 1024);
    writeSizedFile(path.join(root, "dist", "app.js"), 8 * 1024);
    writeSizedFile(path.join(targetDir, "debug", "dummy.bin"), 32 * 1024);

    assert.throws(
      () => safeRemoveDir(root, targetDir),
      /安全拦截/
    );
    assert.throws(
      () => safeRemoveDir(path.join(targetDir, "..", "Cargo.toml"), targetDir),
      /安全拦截/
    );

    const cfg = loadConfig({ rootDir: root });
    const rep = analyzeArtifacts(cfg);
    assert.strictEqual(rep.releases.versions.length, 1);

    const cleanRes = cleanAllArtifacts(cfg, { useCargoClean: false, skipProcessProbe: true });
    assert.ok(cleanRes.reclaimedBytes >= 40 * 1024);
    assert.strictEqual(fs.existsSync(targetDir), false);
    assert.strictEqual(fs.existsSync(path.join(root, "dist")), false);
    assert.strictEqual(
      fs.existsSync(releaseArchive),
      true,
      "cleanAll MUST preserve archived releases/"
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

let passed = 0;
let failed = 0;

for (const t of tests) {
  try {
    t.fn();
    console.log(`PASS  ${t.name}`);
    passed += 1;
  } catch (err) {
    console.error(`FAIL  ${t.name}`);
    console.error(`      ${err && err.stack ? err.stack : err}`);
    failed += 1;
  }
}

console.log(`\nArtifact Engine Test Summary: ${passed} passed, ${failed} failed.`);
if (failed > 0) {
  process.exit(1);
}
