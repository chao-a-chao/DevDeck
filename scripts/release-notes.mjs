import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const ROOT = path.resolve(__dirname, "..");

function parseArgs(argv) {
  const opts = {
    verifyTag: null,
    printVersion: false,
    outPath: null,
    includeChecksums: true,
    platform: "auto",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--verify-tag") {
      opts.verifyTag = argv[++i] ?? "";
    } else if (arg === "--print-version") {
      opts.printVersion = true;
    } else if (arg === "--out") {
      opts.outPath = argv[++i] ?? "";
    } else if (arg === "--platform") {
      opts.platform = (argv[++i] ?? "").toLowerCase();
      if (!["auto", "windows", "macos", "all"].includes(opts.platform)) {
        throw new Error(`--platform 仅支持 auto|windows|macos|all，收到: ${opts.platform}`);
      }
    } else if (arg === "--no-checksums") {
      opts.includeChecksums = false;
    } else {
      throw new Error(`未知参数: ${arg}`);
    }
  }
  return opts;
}

function readJson(relPath) {
  const full = path.join(ROOT, relPath);
  return JSON.parse(fs.readFileSync(full, "utf8"));
}

function readCargoPackageVersion(relPath) {
  const full = path.join(ROOT, relPath);
  const text = fs.readFileSync(full, "utf8");
  const pkgMatch = text.match(/\[package\][\s\S]*?(?=\n\[|$)/);
  if (!pkgMatch) {
    throw new Error(`${relPath} 缺少 [package] 段落`);
  }
  const verMatch = pkgMatch[0].match(/^\s*version\s*=\s*"([^"]+)"/m);
  if (!verMatch) {
    throw new Error(`${relPath} [package] 段落中未找到 version 字段`);
  }
  return verMatch[1];
}

function verifyVersions(expectedTag) {
  const pkg = readJson("package.json");
  const pkgLock = readJson("package-lock.json");
  const tauriConf = readJson("src-tauri/tauri.conf.json");
  const cargoVersion = readCargoPackageVersion("src-tauri/Cargo.toml");

  const entries = [
    ["package.json", pkg.version],
    ["package-lock.json (root)", pkgLock.version],
    ['package-lock.json (packages[""])', pkgLock.packages?.[""]?.version],
    ["src-tauri/Cargo.toml", cargoVersion],
    ["src-tauri/tauri.conf.json", tauriConf.version],
  ];

  const version = pkg.version;
  if (!version || !/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(version)) {
    throw new Error(`package.json 版本号非法: ${String(version)}`);
  }

  const mismatched = entries.filter(([, v]) => v !== version);
  if (mismatched.length > 0) {
    const detail = entries.map(([k, v]) => `  - ${k}: ${v ?? "<missing>"}`).join("\n");
    throw new Error(`各清单文件版本号不一致:\n${detail}`);
  }

  if (expectedTag !== null) {
    const normalized = expectedTag.replace(/^refs\/tags\//, "").trim();
    const want = `v${version}`;
    if (normalized !== want) {
      throw new Error(`Git Tag (${normalized}) 与当前清单版本号 (${want}) 不一致`);
    }
  }

  return version;
}

function extractChangelogSection(version) {
  const changelogPath = path.join(ROOT, "CHANGELOG.md");
  if (!fs.existsSync(changelogPath)) {
    throw new Error("未找到 CHANGELOG.md");
  }
  const raw = fs.readFileSync(changelogPath, "utf8").replace(/\r\n/g, "\n");
  const escaped = version.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const headerRe = new RegExp(`^##\\s+\\[v?${escaped}\\][^\\n]*$`, "m");
  const match = headerRe.exec(raw);
  if (!match) {
    throw new Error(`CHANGELOG.md 中未找到 [v${version}] 对应的版本章节`);
  }

  const startIdx = match.index + match[0].length;
  const rest = raw.slice(startIdx);
  const nextSection = rest.search(/\n##\s+\[/);
  const body = (nextSection === -1 ? rest : rest.slice(0, nextSection))
    .replace(/^\n+/, "")
    .replace(/\n+---\s*$/, "")
    .trim();

  if (!body) {
    throw new Error(`CHANGELOG.md 中 [v${version}] 章节内容为空`);
  }
  return body;
}

function buildChecksumSection(platform, version, heading) {
  const isMac = platform === "macos";
  const sumsFile = isMac ? "SHA256SUMS-macos-arm64.txt" : "SHA256SUMS.txt";
  let sumsPath = path.join(ROOT, "releases", sumsFile);
  if (isMac && !fs.existsSync(sumsPath)) {
    sumsPath = path.join(ROOT, "releases", "SHA256SUMS.txt");
  }
  if (!fs.existsSync(sumsPath)) return null;
  const sums = fs.readFileSync(sumsPath, "utf8").trim();
  if (!sums) return null;
  const assetLines = isMac
    ? [
        `- \`DevDeck_${version}_aarch64.dmg\`：macOS（Apple Silicon / arm64）DMG 安装包`,
        "- `devdeck`：macOS 免安装命令行可执行文件（首次运行需在「系统设置 → 隐私与安全性」放行）",
        "- `SHA256SUMS-macos-arm64.txt` / `release-manifest-macos-arm64.json`：macOS 构建校验和与发布清单",
      ]
    : [
        `- \`DevDeck_${version}_x64-setup.exe\`：Windows 10/11 x64 NSIS 安装包`,
        "- `devdeck.exe`：免安装绿色便携可执行文件",
        "- `SHA256SUMS.txt` / `release-manifest.json`：构建校验和与发布清单",
      ];
  return [heading, "", ...assetLines, "", "```text", sums, "```"].join("\n");
}

function buildReleaseNotes(version, includeChecksums, platformMode = "auto") {
  const changelogBody = extractChangelogSection(version);
  const sections = [changelogBody];

  if (includeChecksums) {
    if (platformMode === "all") {
      const winSection = buildChecksumSection(
        "windows",
        version,
        "### 交付产物与 SHA-256 校验（Windows x64）"
      );
      if (winSection) sections.push(winSection);
      const macSection = buildChecksumSection(
        "macos",
        version,
        "### 交付产物与 SHA-256 校验（macOS Apple Silicon）"
      );
      if (macSection) sections.push(macSection);
    } else {
      const resolved =
        platformMode === "auto" ? (process.platform === "darwin" ? "macos" : "windows") : platformMode;
      const section = buildChecksumSection(resolved, version, "### 交付产物与 SHA-256 校验");
      if (section) sections.push(section);
    }
  }

  return `${sections.join("\n\n---\n\n")}\n`;
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const version = verifyVersions(opts.verifyTag);

  if (opts.printVersion) {
    process.stdout.write(`${version}\n`);
    return;
  }

  const notes = buildReleaseNotes(version, opts.includeChecksums, opts.platform);
  if (opts.outPath) {
    const target = path.resolve(ROOT, opts.outPath);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, notes, "utf8");
    console.log(`[DevDeck Release] 已生成 v${version} Release Notes -> ${path.relative(ROOT, target)}`);
  } else {
    process.stdout.write(notes);
  }
}

try {
  main();
} catch (err) {
  console.error(`[DevDeck Release] 校验/生成失败: ${err.message || err}`);
  process.exit(1);
}
