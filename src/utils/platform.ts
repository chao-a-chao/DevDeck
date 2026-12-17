/**
 * Runtime platform detection & UI text helpers.
 * macOS uses ⌘ shortcuts, native traffic lights and POSIX shells; Windows keeps Ctrl / UAC.
 */
export type PlatformOs = "macos" | "windows" | "linux";

function detectOs(): PlatformOs {
  const ua = typeof navigator !== "undefined" ? navigator.userAgent : "";
  if (/Macintosh|Mac OS X/i.test(ua) && !/iPhone|iPad|iPod/i.test(ua)) return "macos";
  if (/Windows/i.test(ua)) return "windows";
  return "linux";
}

export const PLATFORM_OS: PlatformOs = detectOs();
export const IS_MACOS = PLATFORM_OS === "macos";
export const IS_WINDOWS = PLATFORM_OS === "windows";
export const DEFAULT_TERMINAL_SHELL = IS_MACOS ? "zsh" : "powershell";

/** "⌘B" on macOS, "Ctrl+B" on Windows/Linux. */
export function shortcut(key: string): string {
  return IS_MACOS ? `⌘${key.toUpperCase()}` : `Ctrl+${key.toUpperCase()}`;
}

/**
 * Tag <html data-platform="..."> for CSS (traffic-light padding, hiding custom window controls)
 * and rewrite static "Ctrl+X" shortcut hints in the DOM to macOS ⌘ symbols.
 */
export function applyPlatformToDocument(): void {
  const root = document.documentElement;
  root.dataset.platform = PLATFORM_OS;
  if (!IS_MACOS) return;

  // Order matters: combined modifiers first (Ctrl+Shift+Enter -> ⇧⌘Enter).
  const swap = (raw: string) =>
    raw
      .replace(/Ctrl\+Shift\+/g, "⇧⌘")
      .replace(/Ctrl\+Alt\+/g, "⌥⌘")
      .replace(/Ctrl\+/g, "⌘");

  document.querySelectorAll<HTMLElement>("[title]").forEach((el) => {
    const t = el.getAttribute("title");
    if (t && t.includes("Ctrl+")) el.setAttribute("title", swap(t));
  });
  document.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("[placeholder]").forEach((el) => {
    const p = el.getAttribute("placeholder");
    if (p && p.includes("Ctrl+")) el.setAttribute("placeholder", swap(p));
  });
  document.querySelectorAll("kbd").forEach((el) => {
    if (el.textContent && el.textContent.includes("Ctrl+")) {
      el.textContent = swap(el.textContent);
    }
  });

  // Static HTML fallbacks that are visible before the first view render.
  const setText = (id: string, text: string) => {
    const el = document.getElementById(id);
    if (el) el.textContent = text;
  };
  setText("term-admin-badge", "● 本机终端");
  setText("term-auth-title", "启动交互终端");
  setText(
    "term-auth-desc",
    "在 macOS 上以当前用户身份直接启动本地交互终端会话，无需管理员授权，退出 DevDeck 时自动关闭。"
  );
  setText("btn-term-authorize", "启动终端");

  const restart = document.getElementById("btn-term-restart");
  if (restart) restart.setAttribute("title", "重新启动终端");
  const explorer = document.getElementById("btn-proj-explorer");
  if (explorer) explorer.setAttribute("title", "在访达中打开目录");
  const authMark = document.querySelector<HTMLElement>(".term-auth-mark");
  if (authMark) authMark.textContent = ">_";

  const shellSelect = document.getElementById("term-shell-select") as HTMLSelectElement | null;
  if (shellSelect) {
    shellSelect.innerHTML = "";
    for (const [value, label] of [
      ["zsh", "Zsh"],
      ["bash", "Bash"],
      ["fish", "Fish"],
      ["sh", "sh"],
    ] as const) {
      const opt = document.createElement("option");
      opt.value = value;
      opt.textContent = label;
      shellSelect.append(opt);
    }
  }
}
