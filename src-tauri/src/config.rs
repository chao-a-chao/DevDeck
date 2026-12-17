use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub settings: AppSettings,
    #[serde(default)]
    pub groups: Vec<ProjectGroup>,
    #[serde(default)]
    pub projects: Vec<ProjectConfig>,
}

fn default_version() -> u32 {
    1
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            version: 1,
            settings: AppSettings::default(),
            groups: Vec::new(),
            projects: Vec::new(),
        }
    }
}

pub const DEFAULT_THEME: &str = "mist-blue";

pub const VALID_THEMES: &[&str] = &[
    "frost-crimson",
    "mist-blue",
    "muted-sage",
    "cloud-blue",
    "dusty-rose",
    "pale-sage",
    "warm-oat",
];

pub fn normalize_theme(raw: &str) -> String {
    let trimmed = raw.trim();
    if VALID_THEMES.contains(&trimmed) {
        trimmed.to_string()
    } else {
        DEFAULT_THEME.to_string()
    }
}

pub fn is_light_theme(theme: &str) -> bool {
    matches!(theme, "cloud-blue" | "dusty-rose" | "pale-sage" | "warm-oat")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_editor")]
    pub default_editor: String,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_true")]
    pub release_webview_on_tray: bool,
    #[serde(default = "default_max_log_lines")]
    pub max_log_lines: usize,
    #[serde(default = "default_max_log_bytes")]
    pub max_log_bytes_per_project: usize,
    #[serde(default = "default_true")]
    pub inject_fullstack_env: bool,
    #[serde(default)]
    pub auto_start_on_boot: bool,
}

fn default_theme() -> String {
    DEFAULT_THEME.to_string()
}

fn default_editor() -> String {
    "code".to_string()
}

fn default_true() -> bool {
    true
}

fn default_max_log_lines() -> usize {
    3000
}

fn default_max_log_bytes() -> usize {
    1_048_576
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            default_editor: default_editor(),
            minimize_to_tray: true,
            release_webview_on_tray: true,
            max_log_lines: default_max_log_lines(),
            max_log_bytes_per_project: default_max_log_bytes(),
            inject_fullstack_env: true,
            auto_start_on_boot: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub project_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StopCommand {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_stop_cmd_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_stop_cmd_timeout_ms() -> u64 {
    15_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectConfig {
    pub id: String,
    pub name: String,
    pub cwd: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub stop_command: Option<StopCommand>,
    #[serde(default = "default_stop_timeout_ms")]
    pub stop_timeout_ms: u64,
    #[serde(default)]
    pub extra_paths: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub expected_port: Option<u16>,
    #[serde(default)]
    pub auto_open_browser: bool,
}

fn default_stop_timeout_ms() -> u64 {
    5_000
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WindowGeometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub maximized: bool,
}

impl WindowGeometry {
    /// Reject Windows minimized sentinel (-32000, -32000) or degenerate sizes.
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.x > -10_000.0
            && self.y > -10_000.0
            && self.x < 30_000.0
            && self.y < 30_000.0
            && self.width >= 600.0
            && self.height >= 400.0
            && self.width <= 16_000.0
            && self.height <= 10_000.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiState {
    #[serde(default)]
    pub window: Option<WindowGeometry>,
    #[serde(default)]
    pub collapsed_group_ids: Vec<String>,
    #[serde(default)]
    pub active_project_id: Option<String>,
    #[serde(default = "default_active_tab")]
    pub active_tab: String,
    #[serde(default = "default_true")]
    pub only_dev_ports: bool,
    #[serde(default = "default_console_sub_tab")]
    pub console_sub_tab: String,
    #[serde(default = "default_git_view_mode")]
    pub git_view_mode: String,
    #[serde(default = "default_true")]
    pub git_all_branches: bool,
    #[serde(default = "default_git_split_ratio")]
    pub git_split_ratio: f64,
    #[serde(default = "default_terminal_shell")]
    pub terminal_shell: String,
    #[serde(default)]
    pub sidebar_collapsed: bool,
}

fn default_active_tab() -> String {
    "workspace".to_string()
}

fn default_console_sub_tab() -> String {
    "logs".to_string()
}

fn default_git_view_mode() -> String {
    "tree".to_string()
}

pub const DEFAULT_GIT_SPLIT_RATIO: f64 = 0.38;

fn default_git_split_ratio() -> f64 {
    DEFAULT_GIT_SPLIT_RATIO
}

pub fn clamp_git_split_ratio(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(0.15, 0.78)
    } else {
        DEFAULT_GIT_SPLIT_RATIO
    }
}

fn default_terminal_shell() -> String {
    if cfg!(target_os = "macos") {
        "zsh".to_string()
    } else if cfg!(target_os = "windows") {
        "powershell".to_string()
    } else {
        "bash".to_string()
    }
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            window: None,
            collapsed_group_ids: Vec::new(),
            active_project_id: None,
            active_tab: default_active_tab(),
            only_dev_ports: true,
            console_sub_tab: default_console_sub_tab(),
            git_view_mode: default_git_view_mode(),
            git_all_branches: true,
            git_split_ratio: default_git_split_ratio(),
            terminal_shell: default_terminal_shell(),
            sidebar_collapsed: false,
        }
    }
}

/// Manages separated persistence for `config.json` and `ui-state.json`.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    base_dir: PathBuf,
}

impl ConfigStore {
    /// Resolve storage directory:
    /// - If `.portable` exists alongside the executable, store directly next to the exe.
    /// - Otherwise store under `%APPDATA%\DevDeck`.
    #[cfg(windows)]
    pub fn resolve_default() -> Self {
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                if exe_dir.join(".portable").exists() {
                    return Self::with_dir(exe_dir.to_path_buf());
                }
            }
        }

        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("DevDeck");
        Self::with_dir(base)
    }

    /// macOS/Linux storage directory resolution:
    /// - `.portable` next to the executable OR next to the `.app` bundle enables portable mode.
    /// - Otherwise `~/Library/Application Support/DevDeck` on macOS (XDG on other Unix).
    #[cfg(unix)]
    pub fn resolve_default() -> Self {
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                let mut candidates = vec![exe_dir.to_path_buf()];
                // DevDeck.app/Contents/MacOS/devdeck -> DevDeck.app/.. (bundle's parent directory)
                if let Some(bundle_parent) = exe_dir
                    .parent()
                    .and_then(|p| p.parent())
                    .and_then(|p| p.parent())
                {
                    candidates.push(bundle_parent.to_path_buf());
                }
                for dir in candidates {
                    if dir.join(".portable").exists() {
                        return Self::with_dir(dir);
                    }
                }
            }
        }

        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        #[cfg(target_os = "macos")]
        let base = home
            .join("Library")
            .join("Application Support")
            .join("DevDeck");
        #[cfg(not(target_os = "macos"))]
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("DevDeck");
        Self::with_dir(base)
    }

    pub fn with_dir(base_dir: PathBuf) -> Self {
        Self { base_dir }
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn config_path(&self) -> PathBuf {
        self.base_dir.join("config.json")
    }

    pub fn ui_state_path(&self) -> PathBuf {
        self.base_dir.join("ui-state.json")
    }

    pub fn load_config(&self) -> WorkspaceConfig {
        let path = self.config_path();
        match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<WorkspaceConfig>(&raw) {
                Ok(mut cfg) => {
                    cfg.settings.theme = normalize_theme(&cfg.settings.theme);
                    // Enforce sane floors on log limits
                    if cfg.settings.max_log_lines < 100 {
                        cfg.settings.max_log_lines = 100;
                    }
                    if cfg.settings.max_log_bytes_per_project < 65_536 {
                        cfg.settings.max_log_bytes_per_project = 65_536;
                    }
                    cfg
                }
                Err(err) => {
                    eprintln!("[DevDeck] Failed to parse {}: {}", path.display(), err);
                    WorkspaceConfig::default()
                }
            },
            Err(_) => WorkspaceConfig::default(),
        }
    }

    pub fn save_config(&self, config: &WorkspaceConfig) -> Result<(), String> {
        let mut sanitized = config.clone();
        sanitized.settings.theme = normalize_theme(&sanitized.settings.theme);
        let json = serde_json::to_string_pretty(&sanitized)
            .map_err(|e| format!("序列化配置失败: {}", e))?;
        atomic_write(&self.config_path(), json.as_bytes())
    }

    pub fn load_ui_state(&self) -> UiState {
        let path = self.ui_state_path();
        match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<UiState>(&raw) {
                Ok(mut st) => {
                    if let Some(ref geo) = st.window {
                        if !geo.is_valid() {
                            st.window = None;
                        }
                    }
                    st.git_split_ratio = clamp_git_split_ratio(st.git_split_ratio);
                    st
                }
                Err(_) => UiState::default(),
            },
            Err(_) => UiState::default(),
        }
    }

    pub fn save_ui_state(&self, state: &UiState) -> Result<(), String> {
        let mut sanitized = state.clone();
        if let Some(ref geo) = sanitized.window {
            if !geo.is_valid() {
                sanitized.window = None;
            }
        }
        sanitized.git_split_ratio = clamp_git_split_ratio(sanitized.git_split_ratio);
        let json = serde_json::to_string_pretty(&sanitized)
            .map_err(|e| format!("序列化界面状态失败: {}", e))?;
        atomic_write(&self.ui_state_path(), json.as_bytes())
    }
}

/// Atomic file write: same-directory temp file -> flush + sync_all -> atomic rename.
pub fn atomic_write(target: &Path, data: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("无效的目标路径: {}", target.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("创建目录 {} 失败: {}", parent.display(), e))?;

    let file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("data");
    let tmp_path = parent.join(format!(".{}.{}.tmp", file_name, Uuid::new_v4()));

    {
        let mut file = File::create(&tmp_path)
            .map_err(|e| format!("创建临时文件 {} 失败: {}", tmp_path.display(), e))?;
        file.write_all(data)
            .map_err(|e| format!("写入临时文件失败: {}", e))?;
        file.sync_all()
            .map_err(|e| format!("刷盘 sync_all 失败: {}", e))?;
    }

    let mut last_err = None;
    for attempt in 0..4 {
        match fs::rename(&tmp_path, target) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(12 * (attempt + 1)));
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(format!(
        "原子替换 {} 失败: {}",
        target.display(),
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into())
    ))
}

/// Sync Windows HKCU Run registry entry for开机自启 (`--minimized`).
#[cfg(windows)]
pub fn sync_auto_start_registry(enabled: bool) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let subkey = to_wide_null("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = to_wide_null("DevDeck");

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status.is_err() {
            return Err(format!("打开自启注册表项失败: {:?}", status));
        }

        let result = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("获取当前可执行文件路径失败: {}", e))?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let wide = to_wide_null(&cmd);
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let st = RegSetValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                0,
                REG_SZ,
                Some(bytes),
            );
            if st.is_err() {
                Err(format!("写入开机自启注册表失败: {:?}", st))
            } else {
                Ok(())
            }
        } else {
            let st = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
            if st.is_err() && st != ERROR_FILE_NOT_FOUND {
                Err(format!("移除开机自启注册表失败: {:?}", st))
            } else {
                Ok(())
            }
        };

        let _ = RegCloseKey(hkey);
        result
    }
}

/// macOS login item: write/remove a per-user LaunchAgent plist (`~/Library/LaunchAgents`).
/// The agent launches DevDeck with `--minimized` so it boots silently into the menu bar.
#[cfg(target_os = "macos")]
pub fn sync_auto_start_registry(enabled: bool) -> Result<(), String> {
    use std::process::Command;

    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "无法获取 HOME 目录".to_string())?;
    let agents_dir = home.join("Library").join("LaunchAgents");
    let plist_path = agents_dir.join("com.devdeck.app.plist");
    let uid = unsafe { libc::getuid() };
    let domain = format!("gui/{}", uid);

    if !enabled {
        if plist_path.exists() {
            let _ = Command::new("launchctl")
                .args(["bootout", &domain])
                .arg(&plist_path)
                .status();
            let _ = fs::remove_file(&plist_path);
        }
        return Ok(());
    }

    let exe = std::env::current_exe()
        .map_err(|e| format!("获取当前可执行文件路径失败: {}", e))?;
    let exe_xml = exe
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.devdeck.app</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>--minimized</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#,
        exe_xml
    );

    fs::create_dir_all(&agents_dir).map_err(|e| format!("创建 LaunchAgents 目录失败: {}", e))?;
    atomic_write(&plist_path, plist.as_bytes())?;

    // Re-register the agent so changes take effect immediately (ignore errors if already loaded)
    let _ = Command::new("launchctl")
        .args(["bootout", &domain])
        .arg(&plist_path)
        .status();
    let status = Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(&plist_path)
        .status()
        .map_err(|e| format!("注册登录项失败: {}", e))?;
    if !status.success() {
        return Err("注册登录项失败：launchctl bootstrap 返回非零状态".into());
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn sync_auto_start_registry(_enabled: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_atomic_save_and_load_separated_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::with_dir(dir.path().to_path_buf());

        let mut cfg = WorkspaceConfig::default();
        cfg.projects.push(ProjectConfig {
            id: "prj_1".into(),
            name: "demo".into(),
            cwd: "C:\\demo".into(),
            command: "pnpm".into(),
            args: vec!["run".into(), "dev".into()],
            stop_command: None,
            stop_timeout_ms: 5000,
            extra_paths: vec![],
            env: BTreeMap::new(),
            expected_port: Some(5173),
            auto_open_browser: false,
        });
        store.save_config(&cfg).unwrap();

        let ui = UiState {
            window: Some(WindowGeometry {
                x: 120.0,
                y: 80.0,
                width: 1280.0,
                height: 820.0,
                maximized: false,
            }),
            collapsed_group_ids: vec!["grp_1".into()],
            active_project_id: Some("prj_1".into()),
            active_tab: "workspace".into(),
            only_dev_ports: true,
            ..UiState::default()
        };
        store.save_ui_state(&ui).unwrap();

        let loaded_cfg = store.load_config();
        assert_eq!(loaded_cfg.projects.len(), 1);
        assert_eq!(loaded_cfg.projects[0].name, "demo");

        let loaded_ui = store.load_ui_state();
        assert_eq!(loaded_ui.window, ui.window);
        assert_eq!(loaded_ui.active_project_id.as_deref(), Some("prj_1"));

        // Minimized sentinel (-32000, -32000) must be filtered out
        let mut bad_ui = ui.clone();
        bad_ui.window = Some(WindowGeometry {
            x: -32000.0,
            y: -32000.0,
            width: 160.0,
            height: 28.0,
            maximized: false,
        });
        store.save_ui_state(&bad_ui).unwrap();
        assert!(store.load_ui_state().window.is_none());

        // Legacy workspace.json containing removed port-ready trigger or openEditorAsAdmin fields must still load cleanly
        let legacy_json = r#"{
            "version": 1,
            "settings": {
                "openEditorAsAdmin": true
            },
            "groups": [{
                "id": "grp_legacy",
                "name": "旧分组",
                "projectIds": ["prj_1"],
                "waitForPortReady": true,
                "readyTimeoutMs": 15000,
                "startupDelayMs": 500
            }],
            "projects": []
        }"#;
        let parsed: WorkspaceConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.groups.len(), 1);
        assert_eq!(parsed.groups[0].id, "grp_legacy");
        assert_eq!(parsed.groups[0].project_ids, vec!["prj_1"]);
        assert_eq!(parsed.settings.theme, DEFAULT_THEME);
    }

    #[test]
    fn test_theme_persistence_validation_and_sidebar_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::with_dir(dir.path().to_path_buf());

        // Default config uses V6-1 mist-blue
        let default_cfg = store.load_config();
        assert_eq!(default_cfg.settings.theme, "mist-blue");
        assert!(!is_light_theme(&default_cfg.settings.theme));

        // Every valid Morandi theme round-trips cleanly
        for &theme in VALID_THEMES {
            let mut cfg = WorkspaceConfig::default();
            cfg.settings.theme = theme.to_string();
            store.save_config(&cfg).unwrap();
            let loaded = store.load_config();
            assert_eq!(loaded.settings.theme, theme);
        }

        // Unknown / corrupted legacy theme safely falls back to mist-blue on load
        let unknown_json = r#"{
            "version": 1,
            "settings": { "theme": "neon-rainbow-legacy" },
            "groups": [],
            "projects": []
        }"#;
        fs::write(store.config_path(), unknown_json).unwrap();
        let loaded_fallback = store.load_config();
        assert_eq!(loaded_fallback.settings.theme, "mist-blue");

        // Saving an invalid theme also sanitizes to mist-blue
        let mut bad_cfg = WorkspaceConfig::default();
        bad_cfg.settings.theme = "unknown-id".into();
        store.save_config(&bad_cfg).unwrap();
        assert_eq!(store.load_config().settings.theme, "mist-blue");

        // Light vs dark family detection
        assert!(!is_light_theme("frost-crimson"));
        assert!(!is_light_theme("mist-blue"));
        assert!(!is_light_theme("muted-sage"));
        assert!(is_light_theme("cloud-blue"));
        assert!(is_light_theme("dusty-rose"));
        assert!(is_light_theme("pale-sage"));
        assert!(is_light_theme("warm-oat"));

        // UiState sidebar_collapsed defaults false and git_split_ratio defaults 0.38 on legacy JSON
        let legacy_ui_json = r#"{ "activeTab": "workspace" }"#;
        fs::write(store.ui_state_path(), legacy_ui_json).unwrap();
        let legacy_ui = store.load_ui_state();
        assert!(!legacy_ui.sidebar_collapsed);
        assert!((legacy_ui.git_split_ratio - DEFAULT_GIT_SPLIT_RATIO).abs() < 1e-6);

        let ui = UiState {
            sidebar_collapsed: true,
            git_split_ratio: 0.52,
            ..Default::default()
        };
        store.save_ui_state(&ui).unwrap();
        let loaded_ui = store.load_ui_state();
        assert!(loaded_ui.sidebar_collapsed);
        assert!((loaded_ui.git_split_ratio - 0.52).abs() < 1e-6);

        // Out-of-range split ratio clamps cleanly on save/load
        let extreme_ui = UiState {
            git_split_ratio: 9.5,
            ..Default::default()
        };
        store.save_ui_state(&extreme_ui).unwrap();
        assert!((store.load_ui_state().git_split_ratio - 0.78).abs() < 1e-6);
    }
}
