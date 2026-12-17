use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use unicase::UniCase;

/// Case-insensitive ordered Windows environment map preserving canonical key casing.
#[derive(Debug, Clone, Default)]
pub struct WinEnvMap {
    inner: IndexMap<UniCase<String>, (String, String)>,
}

impl WinEnvMap {
    pub fn new() -> Self {
        Self {
            inner: IndexMap::new(),
        }
    }

    pub fn from_current_process() -> Self {
        let mut map = Self::new();
        for (k, v) in std::env::vars() {
            map.insert(k, v);
        }
        map
    }

    /// Insert or update a key case-insensitively without creating duplicate keys like `Path` vs `PATH`.
    pub fn insert(&mut self, key: String, value: String) {
        let lookup = UniCase::new(key.clone());
        if let Some((existing_key, existing_val)) = self.inner.get_mut(&lookup) {
            *existing_val = value;
            // Preserve canonical casing if already present (e.g. `Path`), unless empty
            if existing_key.is_empty() {
                *existing_key = key;
            }
        } else {
            self.inner.insert(lookup, (key, value));
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.inner
            .get(&UniCase::new(key.to_string()))
            .map(|(_, v)| v.as_str())
    }

    pub fn remove(&mut self, key: &str) -> Option<String> {
        self.inner
            .shift_remove(&UniCase::new(key.to_string()))
            .map(|(_, v)| v)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.inner.values().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Expand `%VAR%` placeholders purely against this in-memory case-insensitive dictionary
    /// (never calls stale process-level `ExpandEnvironmentStringsW`).
    /// Supports chained references up to depth 5 while keeping unknown `%NAME%` intact.
    pub fn expand_vars(&self, input: &str) -> String {
        let mut current = input.to_string();
        for _ in 0..5 {
            let expanded = expand_once(&current, self);
            if expanded == current {
                break;
            }
            current = expanded;
        }
        current
    }

    /// Build a Windows `CREATE_UNICODE_ENVIRONMENT` environment block:
    /// sorted case-insensitively as `KEY=VALUE\0...KEY=VALUE\0\0` in UTF-16.
    pub fn to_utf16_env_block(&self) -> Vec<u16> {
        let mut pairs: Vec<(&str, &str)> = self.iter().collect();
        pairs.sort_by_key(|a| a.0.to_ascii_uppercase());

        let mut block: Vec<u16> = Vec::with_capacity(pairs.len() * 32);
        for (k, v) in pairs {
            if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
                continue;
            }
            block.extend(k.encode_utf16());
            block.push('=' as u16);
            block.extend(v.encode_utf16());
            block.push(0);
        }
        block.push(0);
        if block.len() == 1 {
            block.push(0);
        }
        block
    }
}

fn expand_once(input: &str, env: &WinEnvMap) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        // POSIX shells use `$VAR` / `${VAR}`; Windows uses `%VAR%`. Support the
        // matching syntax per platform (plus `%VAR%` on Unix for legacy configs).
        #[cfg(unix)]
        if bytes[i] == b'$' {
            let rest = &input[i + 1..];
            if let Some(after) = rest.strip_prefix('{') {
                if let Some(close) = after.find('}') {
                    let var_name = &after[..close];
                    if !var_name.is_empty() {
                        if let Some(val) = env.get(var_name) {
                            out.push_str(val);
                            i = i + 1 + 1 + close + 1;
                            continue;
                        }
                    }
                }
            } else {
                let name_len = rest
                    .char_indices()
                    .take_while(|(_, c)| c.is_ascii_alphanumeric() || *c == '_')
                    .count();
                if name_len > 0 {
                    let var_name = &rest[..name_len];
                    if let Some(val) = env.get(var_name) {
                        out.push_str(val);
                        i += 1 + name_len;
                        continue;
                    }
                }
            }
            out.push('$');
            i += 1;
            continue;
        }
        if bytes[i] == b'%' {
            if let Some(rel_end) = input[i + 1..].find('%') {
                let end = i + 1 + rel_end;
                let var_name = &input[i + 1..end];
                if !var_name.is_empty() {
                    if let Some(val) = env.get(var_name) {
                        out.push_str(val);
                        i = end + 1;
                        continue;
                    }
                }
                // Unknown or empty `%%`: keep literal up to opening `%` or closing `%`
                out.push('%');
                i += 1;
                continue;
            }
        }
        // Safe UTF-8 character copy
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

#[derive(Debug, Clone)]
pub struct RegistryEnvEntry {
    pub name: String,
    pub value: String,
    pub is_expand_sz: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RegistryEnvSnapshot {
    pub hklm: Vec<RegistryEnvEntry>,
    pub hkcu: Vec<RegistryEnvEntry>,
}

/// Merge base process env + fresh HKLM/HKCU registry env + fullstack env + project env + Path dedup.
/// Pure function taking an explicit `RegistryEnvSnapshot` so it is 100% deterministic and unit-testable.
pub fn build_merged_env(
    base_env: WinEnvMap,
    registry: &RegistryEnvSnapshot,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    inject_fullstack_env: bool,
) -> WinEnvMap {
    let mut env = base_env;
    let fallback_process_path = env.get("Path").map(|s| s.to_string());

    let mut hklm_path: Option<(String, bool)> = None;
    let mut hkcu_path: Option<(String, bool)> = None;

    // Track entries that require REG_EXPAND_SZ expansion after all raw keys are loaded
    let mut expand_keys: Vec<String> = Vec::new();

    for entry in &registry.hklm {
        if entry.name.eq_ignore_ascii_case("Path") {
            hklm_path = Some((entry.value.clone(), entry.is_expand_sz));
        } else {
            env.insert(entry.name.clone(), entry.value.clone());
            if entry.is_expand_sz {
                expand_keys.push(entry.name.clone());
            }
        }
    }

    for entry in &registry.hkcu {
        if entry.name.eq_ignore_ascii_case("Path") {
            hkcu_path = Some((entry.value.clone(), entry.is_expand_sz));
        } else {
            env.insert(entry.name.clone(), entry.value.clone());
            if entry.is_expand_sz {
                expand_keys.push(entry.name.clone());
            }
        }
    }

    // Inject fullstack ANSI / Python UTF-8 env vars (user project_env may override)
    if inject_fullstack_env {
        env.insert("FORCE_COLOR".into(), "1".into());
        env.insert("CLICOLOR_FORCE".into(), "1".into());
        env.insert("SPRING_OUTPUT_ANSI_ENABLED".into(), "ALWAYS".into());
        env.insert("PYTHONUTF8".into(), "1".into());
        env.insert("PYTHONUNBUFFERED".into(), "1".into());
    }

    // Apply project-level overrides (non-PATH first so Path expansion can reference them too)
    let mut project_path_override: Option<String> = None;
    let mut project_java_home: Option<String> = None;
    for (k, v) in project_env {
        if k.eq_ignore_ascii_case("Path") {
            project_path_override = Some(v.clone());
        } else {
            if k.eq_ignore_ascii_case("JAVA_HOME") && !v.trim().is_empty() {
                project_java_home = Some(v.clone());
            }
            env.insert(k.clone(), v.clone());
            if v.contains('%') {
                expand_keys.push(k.clone());
            }
        }
    }

    // Expand all REG_EXPAND_SZ keys in-memory against our newly built dictionary
    for key in expand_keys {
        if let Some(raw) = env.get(&key).map(|s| s.to_string()) {
            let expanded = env.expand_vars(&raw);
            env.insert(key, expanded);
        }
    }

    // Assemble PATH strictly in priority order:
    // extraPaths -> project PATH override (if any) -> HKLM\Path -> HKCU\Path (fallback process PATH if registry empty)
    let mut path_segments: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_path_list = |raw_list: &str, should_expand: bool| {
        let effective = if should_expand {
            env.expand_vars(raw_list)
        } else {
            raw_list.to_string()
        };
        for seg in effective.split(';') {
            let trimmed = seg.trim().trim_matches('"');
            if trimmed.is_empty() {
                continue;
            }
            let norm = trimmed.trim_end_matches(['\\', '/']).to_ascii_lowercase();
            if norm.is_empty() {
                continue;
            }
            if seen.insert(norm) {
                path_segments.push(trimmed.to_string());
            }
        }
    };

    // Project-selected JDK (JAVA_HOME) wins over global PATH so `java` / `mvnw` resolve to it.
    if project_java_home.is_some() {
        if let Some(jh) = env.get("JAVA_HOME").map(|s| s.to_string()) {
            let trimmed = jh.trim().trim_end_matches(['\\', '/']);
            if !trimmed.is_empty() {
                push_path_list(&format!("{}\\bin", trimmed), true);
            }
        }
    }

    for p in extra_paths {
        push_path_list(p, true);
    }

    if let Some(ref proj_p) = project_path_override {
        push_path_list(proj_p, true);
    }

    let mut had_registry_path = false;
    if let Some((ref sys_p, _)) = hklm_path {
        had_registry_path = true;
        // Always expand %VAR% in PATH (even if stored as REG_SZ by some installers)
        push_path_list(sys_p, true);
    }
    if let Some((ref usr_p, _)) = hkcu_path {
        had_registry_path = true;
        push_path_list(usr_p, true);
    }

    if !had_registry_path {
        if let Some(ref proc_p) = fallback_process_path {
            push_path_list(proc_p, true);
        }
    }

    env.insert("Path".into(), path_segments.join(";"));
    env
}

/// Read live HKLM & HKCU registry Environment tables and assemble the fresh environment.
#[cfg(windows)]
pub fn build_fresh_project_env(
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    inject_fullstack_env: bool,
) -> WinEnvMap {
    let base = WinEnvMap::from_current_process();
    let snapshot = read_windows_registry_env();
    build_merged_env(base, &snapshot, extra_paths, project_env, inject_fullstack_env)
}

/// macOS/Linux counterpart: merge the current process env with the user's login-shell
/// environment (critical for GUI apps launched from Finder/Dock whose PATH is minimal and
/// misses Homebrew `/opt/homebrew/bin`, nvm, pyenv, etc.), then apply project overrides.
#[cfg(unix)]
pub fn build_fresh_project_env(
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    inject_fullstack_env: bool,
) -> WinEnvMap {
    let base = WinEnvMap::from_current_process();
    let snapshot = read_windows_registry_env();
    build_merged_env_unix(base, &snapshot, extra_paths, project_env, inject_fullstack_env)
}

#[cfg(unix)]
fn build_merged_env_unix(
    base_env: WinEnvMap,
    login: &RegistryEnvSnapshot,
    extra_paths: &[String],
    project_env: &BTreeMap<String, String>,
    inject_fullstack_env: bool,
) -> WinEnvMap {
    let mut env = base_env;
    let fallback_process_path = env.get("PATH").map(|s| s.to_string());

    let mut login_path: Option<String> = None;
    let mut expand_keys: Vec<String> = Vec::new();

    for entry in &login.hklm {
        if entry.name == "PATH" || entry.name.eq_ignore_ascii_case("Path") {
            login_path = Some(entry.value.clone());
        } else {
            env.insert(entry.name.clone(), entry.value.clone());
        }
    }
    for entry in &login.hkcu {
        if entry.name == "PATH" || entry.name.eq_ignore_ascii_case("Path") {
            login_path = Some(entry.value.clone());
        } else {
            env.insert(entry.name.clone(), entry.value.clone());
        }
    }

    if inject_fullstack_env {
        env.insert("FORCE_COLOR".into(), "1".into());
        env.insert("CLICOLOR_FORCE".into(), "1".into());
        env.insert("SPRING_OUTPUT_ANSI_ENABLED".into(), "ALWAYS".into());
        env.insert("PYTHONUTF8".into(), "1".into());
        env.insert("PYTHONUNBUFFERED".into(), "1".into());
    }

    let mut project_path_override: Option<String> = None;
    let mut project_java_home: Option<String> = None;
    for (k, v) in project_env {
        if k.eq_ignore_ascii_case("PATH") {
            project_path_override = Some(v.clone());
        } else {
            if k.eq_ignore_ascii_case("JAVA_HOME") && !v.trim().is_empty() {
                project_java_home = Some(v.clone());
            }
            env.insert(k.clone(), v.clone());
            if v.contains('$') || v.contains('%') {
                expand_keys.push(k.clone());
            }
        }
    }

    for key in expand_keys {
        if let Some(raw) = env.get(&key).map(|s| s.to_string()) {
            let expanded = env.expand_vars(&raw);
            env.insert(key, expanded);
        }
    }

    let mut path_segments: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_path_list = |raw_list: &str| {
        let effective = env.expand_vars(raw_list);
        for seg in effective.split(':') {
            let trimmed = seg.trim().trim_matches('"');
            if trimmed.is_empty() {
                continue;
            }
            let norm = trimmed.trim_end_matches('/').to_string();
            if norm.is_empty() {
                continue;
            }
            if seen.insert(norm.clone()) {
                path_segments.push(trimmed.to_string());
            }
        }
    };

    // Project-selected JDK (JAVA_HOME) wins over global PATH so `java` / `mvnw` resolve to it.
    if project_java_home.is_some() {
        if let Some(jh) = env.get("JAVA_HOME").map(|s| s.to_string()) {
            let trimmed = jh.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                push_path_list(&format!("{}/bin", trimmed));
            }
        }
    }

    for p in extra_paths {
        push_path_list(p);
    }
    if let Some(ref proj_p) = project_path_override {
        push_path_list(proj_p);
    }
    if let Some(ref lp) = login_path {
        push_path_list(lp);
    }
    if let Some(ref proc_p) = fallback_process_path {
        push_path_list(proc_p);
    }

    env.insert("PATH".into(), path_segments.join(":"));
    env
}

#[cfg(windows)]
pub fn read_windows_registry_env() -> RegistryEnvSnapshot {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    fn read_key(root: HKEY, subkey: &str) -> Vec<RegistryEnvEntry> {
        let mut entries = Vec::new();
        let wide_subkey: Vec<u16> = OsStr::new(subkey)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(wide_subkey.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
                return entries;
            }

            let mut index: u32 = 0;
            let mut name_buf: Vec<u16> = vec![0; 512];
            let mut data_buf: Vec<u8> = vec![0; 4096];

            loop {
                let mut name_len = name_buf.len() as u32;
                let mut data_len = data_buf.len() as u32;
                let mut value_type = REG_VALUE_TYPE(0);

                let status = RegEnumValueW(
                    hkey,
                    index,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    Some(&mut value_type.0),
                    Some(data_buf.as_mut_ptr()),
                    Some(&mut data_len),
                );

                if status == ERROR_NO_MORE_ITEMS {
                    break;
                }
                if status == ERROR_MORE_DATA {
                    if name_len as usize >= name_buf.len() {
                        name_buf.resize(name_len as usize + 128, 0);
                    }
                    if data_len as usize > data_buf.len() {
                        data_buf.resize(data_len as usize + 512, 0);
                    }
                    continue;
                }
                if status != ERROR_SUCCESS {
                    break;
                }

                index += 1;

                if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
                    continue;
                }

                let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                if name.is_empty() {
                    continue;
                }

                let u16_count = (data_len as usize) / 2;
                let mut wide_val: Vec<u16> = Vec::with_capacity(u16_count);
                for &chunk in data_buf[..u16_count * 2].as_chunks::<2>().0 {
                    wide_val.push(u16::from_le_bytes(chunk));
                }
                while wide_val.last() == Some(&0) {
                    wide_val.pop();
                }
                let value = String::from_utf16_lossy(&wide_val);

                entries.push(RegistryEnvEntry {
                    name,
                    value,
                    is_expand_sz: value_type == REG_EXPAND_SZ,
                });
            }

            let _ = RegCloseKey(hkey);
        }

        entries
    }

    RegistryEnvSnapshot {
        hklm: read_key(
            HKEY_LOCAL_MACHINE,
            "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
        ),
        hkcu: read_key(HKEY_CURRENT_USER, "Environment"),
    }
}

/// On macOS/Linux, "registry environment" is emulated by capturing the user's login shell
/// environment (`$SHELL -ilc 'env -0'`). Results are cached briefly so a single start/terminal
/// operation never spawns the shell twice, while edits to `.zshrc` still take effect without
/// restarting DevDeck.
#[cfg(unix)]
pub fn read_windows_registry_env() -> RegistryEnvSnapshot {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static CACHE: std::sync::OnceLock<Mutex<Option<(Instant, RegistryEnvSnapshot)>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));

    {
        let guard = cache.lock().unwrap();
        if let Some((at, snap)) = guard.as_ref() {
            if at.elapsed() < Duration::from_millis(1500) {
                return snap.clone();
            }
        }
    }

    let snapshot = capture_login_shell_env();
    if !snapshot.hklm.is_empty() || !snapshot.hkcu.is_empty() {
        *cache.lock().unwrap() = Some((Instant::now(), snapshot.clone()));
    }
    snapshot
}

/// Spawn `$SHELL -ilc 'env -0'` with a hard timeout and parse NUL-separated `KEY=VALUE` pairs.
#[cfg(unix)]
fn capture_login_shell_env() -> RegistryEnvSnapshot {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty() && Path::new(s).is_file())
        .unwrap_or_else(|| "/bin/zsh".to_string());

    let mut child = match Command::new(&shell)
        .args(["-ilc", "env -0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return RegistryEnvSnapshot::default(),
    };

    let mut stdout_pipe = match child.stdout.take() {
        Some(p) => p,
        None => return RegistryEnvSnapshot::default(),
    };
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });

    let start = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > Duration::from_millis(3500) {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break,
        }
    }
    let raw = reader.join().unwrap_or_default();
    if timed_out && raw.is_empty() {
        return RegistryEnvSnapshot::default();
    }

    let mut non_path: Vec<RegistryEnvEntry> = Vec::new();
    let mut path_entry: Option<RegistryEnvEntry> = None;
    let text = String::from_utf8_lossy(&raw);
    for chunk in text.split('\0') {
        if chunk.is_empty() {
            continue;
        }
        // Interactive shells may prepend banner/noise lines before the first variable.
        let cleaned = match chunk.rfind('\n') {
            Some(pos) if chunk[..pos].find('=').map(|eq| eq < pos).unwrap_or(true) => {
                &chunk[pos + 1..]
            }
            _ => chunk,
        };
        let Some(eq) = cleaned.find('=') else {
            continue;
        };
        let key = &cleaned[..eq];
        let value = &cleaned[eq + 1..];
        if key.is_empty()
            || key.contains(' ')
            || key.contains(':')
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        if matches!(key, "_" | "SHLVL" | "PWD" | "OLDPWD" | "PS1" | "PS2") {
            continue;
        }
        let entry = RegistryEnvEntry {
            name: key.to_string(),
            value: value.to_string(),
            is_expand_sz: false,
        };
        if key == "PATH" {
            path_entry = Some(entry);
        } else {
            non_path.push(entry);
        }
    }

    RegistryEnvSnapshot {
        hklm: non_path,
        hkcu: path_entry.into_iter().collect(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCommand {
    /// Application passed as `lpApplicationName` to `CreateProcessW` (`.exe` directly, or `cmd.exe` for `.cmd`/`.bat`).
    pub application: PathBuf,
    /// Full Win32 `lpCommandLine` string (display / Windows spawn only).
    pub command_line: String,
    /// Arguments portion only (without `argv[0]`), suitable for `ShellExecuteExW` `lpParameters`.
    pub parameters: String,
    /// True if the target executable is a `.cmd` or `.bat` batch script wrapped in `cmd.exe /d /s /c`.
    pub is_batch: bool,
    /// Actual resolved target file on disk.
    pub resolved_path: PathBuf,
    /// Structured argv (used by POSIX `spawn` implementations).
    pub args: Vec<String>,
}

/// Resolve an executable using `which::which_in` with refreshed `PATH` and `PATHEXT`,
/// then format the exact Win32 `lpApplicationName` + `lpCommandLine`.
#[cfg(windows)]
pub fn resolve_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env: &WinEnvMap,
) -> Result<ResolvedCommand, String> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return Err("启动命令不能为空".into());
    }

    let path_var = env.get("Path").unwrap_or("");
    let resolved = resolve_executable_path(trimmed, cwd, path_var, env.get("PATHEXT"))?;

    let ext_lower = resolved
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let is_batch = ext_lower == "cmd" || ext_lower == "bat";

    if is_batch {
        let cmd_exe = resolve_cmd_exe(env);
        let parameters = build_cmd_batch_parameters(&resolved, args)?;
        let command_line = format!(
            "{} {}",
            quote_win32_arg(&cmd_exe.to_string_lossy()),
            parameters
        );
        Ok(ResolvedCommand {
            application: cmd_exe,
            command_line,
            parameters,
            is_batch: true,
            resolved_path: resolved,
            args: args.to_vec(),
        })
    } else {
        let parameters = build_direct_exe_parameters(args)?;
        let command_line = if parameters.is_empty() {
            quote_win32_arg(&resolved.to_string_lossy())
        } else {
            format!(
                "{} {}",
                quote_win32_arg(&resolved.to_string_lossy()),
                parameters
            )
        };
        Ok(ResolvedCommand {
            application: resolved.clone(),
            command_line,
            parameters,
            is_batch: false,
            resolved_path: resolved,
            args: args.to_vec(),
        })
    }
}

/// Resolve an executable on POSIX using the refreshed `PATH` and the executable bit.
#[cfg(unix)]
pub fn resolve_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env: &WinEnvMap,
) -> Result<ResolvedCommand, String> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return Err("启动命令不能为空".into());
    }

    // macOS/Linux Node installs often expose pnpm/yarn only through Corepack
    // (`corepack pnpm ...`), so fall back to the corepack launcher when the shim is absent.
    // Similarly, Maven may only exist inside `~/.m2/wrapper/dists` or a JetBrains IDE bundle
    // (IntelliJ IDEA / OpenIDEA) even though no standalone `mvn` is on PATH.
    let mut effective_args: Vec<String> = args.to_vec();
    let resolved = match resolve_executable_path_unix(trimmed, cwd, env) {
        Ok(p) => p,
        Err(err) => {
            if matches!(trimmed, "pnpm" | "yarn") {
                match resolve_executable_path_unix("corepack", cwd, env) {
                    Ok(corepack) => {
                        effective_args.insert(0, trimmed.to_string());
                        corepack
                    }
                    Err(_) => return Err(err),
                }
            } else if trimmed == "mvn" {
                match find_bundled_maven_unix(env) {
                    Some(mvn) => mvn,
                    None => return Err(err),
                }
            } else {
                return Err(err);
            }
        }
    };

    let mut argv = Vec::with_capacity(effective_args.len() + 1);
    argv.push(resolved.to_string_lossy().to_string());
    argv.extend(effective_args.iter().cloned());
    let command_line = argv
        .iter()
        .map(|a| {
            if a.contains(' ') || a.contains('"') {
                format!("\"{}\"", a.replace('"', "\\\""))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let parameters = effective_args.join(" ");
    Ok(ResolvedCommand {
        application: resolved.clone(),
        command_line,
        parameters,
        is_batch: false,
        resolved_path: resolved,
        args: effective_args,
    })
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(m) => m.is_file() && (m.permissions().mode() & 0o111) != 0,
        Err(_) => false,
    }
}

#[cfg(unix)]
fn resolve_executable_path_unix(program: &str, cwd: &Path, env: &WinEnvMap) -> Result<PathBuf, String> {
    let path_var = env.get("PATH").unwrap_or("");

    // Explicit path (absolute or relative to cwd)
    if program.contains('/') {
        let candidate = Path::new(program);
        let abs = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            cwd.join(candidate)
        };
        if is_executable_file(&abs) {
            return Ok(abs);
        }
        if abs.is_file() {
            return Err(format!(
                "`{}` 存在但没有可执行权限，请执行 chmod +x 后重试",
                abs.display()
            ));
        }
        return Err(format!("找不到可执行文件 `{}`", abs.display()));
    }

    // PATH lookup with executable-bit validation
    if let Ok(found) = which::which_in(program, Some(path_var), cwd) {
        return Ok(found);
    }
    for dir in path_var.split(':') {
        let dir = dir.trim();
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join(program);
        if is_executable_file(&candidate) {
            return Ok(candidate);
        }
    }

    Err(format!(
        "找不到可执行文件 `{}`（请检查工具是否已安装，或将其所在目录加入项目 extraPaths / 全局 PATH）",
        program
    ))
}

#[cfg(unix)]
fn maven_dir_version_key(path: &Path) -> (u32, u32, u32) {
    for comp in path.components().rev() {
        let name = comp.as_os_str().to_string_lossy();
        let rest = name
            .strip_prefix("apache-maven-")
            .or_else(|| name.strip_prefix("maven-"));
        if let Some(rest) = rest {
            let mut nums = rest.split('.').filter_map(|p| p.parse::<u32>().ok());
            return (
                nums.next().unwrap_or(0),
                nums.next().unwrap_or(0),
                nums.next().unwrap_or(0),
            );
        }
    }
    (0, 0, 0)
}

/// Locate a usable `mvn` when no standalone Maven is on PATH:
/// 1. Maven Wrapper distributions cached under `~/.m2/wrapper/dists/apache-maven-*/*/bin/mvn`
/// 2. JetBrains IDE bundled Maven (IntelliJ IDEA / OpenIDEA)
/// 3. SDKMAN / asdf / Homebrew / manual apache-maven folders
#[cfg(unix)]
fn find_bundled_maven_unix(env: &WinEnvMap) -> Option<PathBuf> {
    let home = env
        .get("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from));

    // 1. Maven Wrapper distributions (prefer the highest Maven version)
    if let Some(ref h) = home {
        let dists = h.join(".m2").join("wrapper").join("dists");
        let mut wrapper_candidates: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dists) {
            for entry in entries.filter_map(|e| e.ok()) {
                let dist_dir = entry.path();
                if !dist_dir.is_dir() {
                    continue;
                }
                if let Ok(hashes) = std::fs::read_dir(&dist_dir) {
                    for hash in hashes.filter_map(|e| e.ok()) {
                        let mvn = hash.path().join("bin").join("mvn");
                        if is_executable_file(&mvn) {
                            wrapper_candidates.push(mvn);
                        }
                    }
                }
            }
        }
        wrapper_candidates.sort_by(|a, b| maven_dir_version_key(b).cmp(&maven_dir_version_key(a)));
        if let Some(found) = wrapper_candidates.into_iter().next() {
            return Some(found);
        }
    }

    // 2. JetBrains IDE bundled Maven
    let mut app_dirs = vec![PathBuf::from("/Applications")];
    if let Some(ref h) = home {
        app_dirs.push(h.join("Applications"));
    }
    let mut ide_candidates: Vec<PathBuf> = Vec::new();
    for dir in &app_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let app = entry.path();
            if !app
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("app"))
                .unwrap_or(false)
            {
                continue;
            }
            for rel in [
                "Contents/plugins/maven-plugin/lib/maven3/bin/mvn",
                "Contents/plugins/maven/lib/maven3/bin/mvn",
            ] {
                let cand = app.join(rel);
                if is_executable_file(&cand) {
                    ide_candidates.push(cand);
                    break;
                }
            }
        }
    }
    if !ide_candidates.is_empty() {
        ide_candidates.sort_by_key(|p| {
            let s = p.to_string_lossy();
            if s.contains("IntelliJ IDEA") {
                0
            } else if s.contains("OpenIDEA") {
                1
            } else {
                2
            }
        });
        return ide_candidates.into_iter().next();
    }

    // 3. SDKMAN / asdf / Homebrew / manual apache-maven folders
    let mut direct: Vec<PathBuf> = vec![
        PathBuf::from("/opt/homebrew/opt/maven/bin/mvn"),
        PathBuf::from("/usr/local/opt/maven/bin/mvn"),
    ];
    if let Some(ref h) = home {
        direct.push(h.join(".sdkman/candidates/maven/current/bin/mvn"));
        for base in [
            h.join(".asdf/installs/maven"),
            h.clone(),
        ] {
            let Ok(entries) = std::fs::read_dir(&base) else {
                continue;
            };
            for entry in entries.filter_map(|e| e.ok()) {
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if base.ends_with(".asdf/installs/maven") {
                    let mvn = p.join("bin").join("mvn");
                    if is_executable_file(&mvn) {
                        direct.push(mvn);
                    }
                } else if name.starts_with("apache-maven-") {
                    let mvn = p.join("bin").join("mvn");
                    if is_executable_file(&mvn) {
                        direct.push(mvn);
                    }
                }
            }
        }
    }
    for base in [PathBuf::from("/usr/local"), PathBuf::from("/opt")] {
        let Ok(entries) = std::fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("apache-maven-") {
                let mvn = entry.path().join("bin").join("mvn");
                if is_executable_file(&mvn) {
                    direct.push(mvn);
                }
            }
        }
    }
    direct.into_iter().find(|p| is_executable_file(p))
}

#[cfg(windows)]
fn resolve_executable_path(
    program: &str,
    cwd: &Path,
    path_var: &str,
    pathext: Option<&str>,
) -> Result<PathBuf, String> {
    // 1. Primary path: `which::which_in` using refreshed PATH
    if let Ok(found) = which::which_in(program, Some(path_var), cwd) {
        return Ok(found);
    }

    // 2. If `program` has a path separator (relative or absolute), probe directly with PATHEXT
    let candidate_base = Path::new(program);
    let exts: Vec<String> = pathext
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if program.contains('\\') || program.contains('/') {
        let abs = if candidate_base.is_absolute() {
            candidate_base.to_path_buf()
        } else {
            cwd.join(candidate_base)
        };
        if abs.is_file() {
            return Ok(abs);
        }
        if abs.extension().is_none() {
            for ext in &exts {
                let with_ext = PathBuf::from(format!("{}{}", abs.display(), ext));
                if with_ext.is_file() {
                    return Ok(with_ext);
                }
            }
        }
    } else {
        // Fallback manual scan honoring custom refreshed PATHEXT
        for dir in path_var.split(';') {
            let dir = dir.trim().trim_matches('"');
            if dir.is_empty() {
                continue;
            }
            let base = Path::new(dir).join(program);
            if base.is_file() {
                return Ok(base);
            }
            for ext in &exts {
                let with_ext = PathBuf::from(format!("{}{}", base.display(), ext));
                if with_ext.is_file() {
                    return Ok(with_ext);
                }
            }
        }
    }

    Err(format!(
        "在最新 PATH 中找不到可执行文件 `{}`（请检查工具是否已安装或配置 extraPaths）",
        program
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DetectedIde {
    pub name: String,
    pub path: String,
    pub source: String,
}

/// A locally installed JDK discovered for per-project Java version selection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DetectedJdk {
    pub version: String,
    pub major: u32,
    pub vendor: String,
    pub arch: String,
    pub home: String,
    pub source: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct JdkReleaseMeta {
    version: Option<String>,
    vendor: Option<String>,
    arch: Option<String>,
}

fn parse_jdk_release_file(home: &Path) -> JdkReleaseMeta {
    let mut meta = JdkReleaseMeta::default();
    let Ok(raw) = std::fs::read_to_string(home.join("release")) else {
        return meta;
    };
    for line in raw.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "JAVA_VERSION" => meta.version = Some(value.to_string()),
            "IMPLEMENTOR" => meta.vendor = Some(value.to_string()),
            "OS_ARCH" => meta.arch = Some(value.to_string()),
            _ => {}
        }
    }
    meta
}

pub fn jdk_major_from_version(version: &str) -> u32 {
    let v = version.trim();
    let rest = v.strip_prefix("1.").unwrap_or(v);
    rest.split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0)
}

fn normalize_jdk_arch(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "aarch64" | "arm64" | "arm_64" => "arm64".into(),
        "x86_64" | "amd64" | "x64" => "x64".into(),
        "x86" | "i386" | "i686" => "x86".into(),
        "" => String::new(),
        other => other.to_string(),
    }
}

/// Build a `DetectedJdk` from a candidate JAVA_HOME directory, validating `bin/java(.exe)` exists.
fn build_detected_jdk(
    home: &Path,
    source: &str,
    hint_version: Option<&str>,
    hint_vendor: Option<&str>,
    hint_arch: Option<&str>,
) -> Option<DetectedJdk> {
    let java_bin = if cfg!(windows) {
        home.join("bin").join("java.exe")
    } else {
        home.join("bin").join("java")
    };
    if !java_bin.is_file() {
        return None;
    }
    let meta = parse_jdk_release_file(home);
    let version = meta
        .version
        .or_else(|| hint_version.map(|s| s.to_string()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "unknown".into());
    let vendor = meta
        .vendor
        .or_else(|| hint_vendor.map(|s| s.to_string()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Unknown".into());
    let arch_raw = meta
        .arch
        .or_else(|| hint_arch.map(|s| s.to_string()))
        .unwrap_or_default();
    let major = jdk_major_from_version(&version);
    Some(DetectedJdk {
        version,
        major,
        vendor,
        arch: normalize_jdk_arch(&arch_raw),
        home: home.to_string_lossy().to_string(),
        source: source.to_string(),
    })
}

/// Parse one line of `/usr/libexec/java_home -V` output, e.g.
/// `    21.0.12.1 (arm64) "Microsoft" - "OpenJDK 21.0.12.1" /Users/x/Library/Java/JavaVirtualMachines/ms-21/Contents/Home`
#[cfg(any(target_os = "macos", test))]
fn parse_java_home_list_line(line: &str) -> Option<(String, String, String, String)> {
    let trimmed = line.trim();
    if !trimmed.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;
    for ch in trimmed.chars() {
        match ch {
            '"' => {
                in_quote = !in_quote;
                if !in_quote && !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c if c.is_whitespace() && !in_quote => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.len() < 3 {
        return None;
    }
    let version = tokens[0].clone();
    let mut arch = String::new();
    let mut idx = 1;
    if let Some(t) = tokens.get(idx) {
        if t.starts_with('(') && t.ends_with(')') && t.len() >= 2 {
            arch = t[1..t.len() - 1].to_string();
            idx += 1;
        }
    }
    let home = tokens
        .iter()
        .rev()
        .find(|t| t.starts_with('/'))
        .cloned()?;
    let vendor = tokens
        .get(idx)
        .filter(|t| *t != "-" && !t.starts_with('/'))
        .cloned()
        .unwrap_or_default();
    Some((version, arch, vendor, home))
}

fn jdk_java_binary_name() -> &'static str {
    if cfg!(windows) {
        "java.exe"
    } else {
        "java"
    }
}

fn collect_jdk_homes_in_dir(base: &Path, source: &'static str, out: &mut Vec<(PathBuf, &'static str)>) {
    let java_bin = jdk_java_binary_name();
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let mac_home = path.join("Contents").join("Home");
        if mac_home.join("bin").join(java_bin).is_file() {
            out.push((mac_home, source));
        } else if path.join("bin").join(java_bin).is_file() {
            out.push((path, source));
        }
    }
}

fn collect_jdk_homes_recursive(
    base: &Path,
    depth: u8,
    source: &'static str,
    out: &mut Vec<(PathBuf, &'static str)>,
) {
    if depth == 0 {
        return;
    }
    let java_bin = jdk_java_binary_name();
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let mac_home = path.join("Contents").join("Home");
        if mac_home.join("bin").join(java_bin).is_file() {
            out.push((mac_home, source));
        } else if path.join("bin").join(java_bin).is_file() {
            out.push((path, source));
        } else if depth > 1 {
            collect_jdk_homes_recursive(&path, depth - 1, source, out);
        }
    }
}

/// Probe locally installed JDKs on macOS/Linux: `/usr/libexec/java_home -V`, standard
/// `JavaVirtualMachines` folders, Homebrew openjdk, SDKMAN, jenv, asdf, Gradle and `JAVA_HOME`.
#[cfg(unix)]
pub fn detect_installed_jdks() -> Vec<DetectedJdk> {
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    let mut found: Vec<DetectedJdk> = Vec::new();
    let mut seen_homes: HashSet<String> = HashSet::new();

    let mut push_candidate = |candidate: PathBuf,
                              source: &str,
                              hint_version: Option<&str>,
                              hint_vendor: Option<&str>,
                              hint_arch: Option<&str>| {
        let canonical = std::fs::canonicalize(&candidate).unwrap_or(candidate);
        let Some(jdk) =
            build_detected_jdk(&canonical, source, hint_version, hint_vendor, hint_arch)
        else {
            return;
        };
        if seen_homes.insert(jdk.home.clone()) {
            found.push(jdk);
        }
    };

    // 1. macOS `/usr/libexec/java_home -V` (authoritative registry, prints to stderr)
    #[cfg(target_os = "macos")]
    if let Ok(output) = std::process::Command::new("/usr/libexec/java_home")
        .arg("-V")
        .output()
    {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stderr.lines().chain(stdout.lines()) {
            if let Some((version, arch, vendor, home)) = parse_java_home_list_line(line) {
                push_candidate(
                    PathBuf::from(home),
                    "java_home",
                    Some(&version),
                    if vendor.is_empty() { None } else { Some(&vendor) },
                    if arch.is_empty() { None } else { Some(&arch) },
                );
            }
        }
    }

    // 2. Standard JVM directories and common version managers
    let mut candidates: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(ref h) = home_dir {
        collect_jdk_homes_in_dir(
            &h.join("Library").join("Java").join("JavaVirtualMachines"),
            "java_vm",
            &mut candidates,
        );
        collect_jdk_homes_in_dir(&h.join(".sdkman").join("candidates").join("java"), "sdkman", &mut candidates);
        collect_jdk_homes_in_dir(&h.join(".jenv").join("versions"), "jenv", &mut candidates);
        collect_jdk_homes_in_dir(&h.join(".asdf").join("installs").join("java"), "asdf", &mut candidates);
        collect_jdk_homes_recursive(&h.join(".gradle").join("jdks"), 2, "gradle", &mut candidates);
    }
    collect_jdk_homes_in_dir(
        &PathBuf::from("/Library").join("Java").join("JavaVirtualMachines"),
        "system_java_vm",
        &mut candidates,
    );

    // Homebrew openjdk formulae (/opt/homebrew on Apple Silicon, /usr/local on Intel)
    for brew_opt in [
        PathBuf::from("/opt/homebrew/opt"),
        PathBuf::from("/usr/local/opt"),
    ] {
        let Ok(entries) = std::fs::read_dir(&brew_opt) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.to_ascii_lowercase().starts_with("openjdk") {
                continue;
            }
            let root = entry.path();
            let bundle_home = root
                .join("libexec")
                .join("openjdk.jdk")
                .join("Contents")
                .join("Home");
            if bundle_home.join("bin").join("java").is_file() {
                candidates.push((bundle_home, "homebrew"));
            } else if root.join("bin").join("java").is_file() {
                candidates.push((root, "homebrew"));
            }
        }
    }

    for (home, source) in candidates {
        push_candidate(home, source, None, None, None);
    }

    // 3. Login-shell JAVA_HOME (covers custom install locations)
    let login_env = build_fresh_project_env(&[], &Default::default(), false);
    if let Some(jh) = login_env.get("JAVA_HOME") {
        let trimmed = jh.trim();
        if !trimmed.is_empty() {
            push_candidate(PathBuf::from(trimmed), "env", None, None, None);
        }
    }

    found.sort_by(|a, b| {
        b.major
            .cmp(&a.major)
            .then_with(|| b.version.cmp(&a.version))
            .then_with(|| a.vendor.cmp(&b.vendor))
            .then_with(|| a.home.cmp(&b.home))
    });
    found
}

/// Probe locally installed JDKs on Windows: `JAVA_HOME`, common vendor install roots,
/// IntelliJ `~/.jdks`, SDKMAN, Gradle toolchains and PATH `java.exe`.
#[cfg(windows)]
pub fn detect_installed_jdks() -> Vec<DetectedJdk> {
    let env = build_fresh_project_env(&[], &Default::default(), false);
    let mut found: Vec<DetectedJdk> = Vec::new();
    let mut seen_homes: HashSet<String> = HashSet::new();

    let mut push_candidate = |candidate: PathBuf, source: &str| {
        let canonical = std::fs::canonicalize(&candidate).unwrap_or(candidate);
        let Some(jdk) = build_detected_jdk(&canonical, source, None, None, None) else {
            return;
        };
        if seen_homes.insert(jdk.home.to_ascii_lowercase()) {
            found.push(jdk);
        }
    };

    if let Some(jh) = env.get("JAVA_HOME") {
        let trimmed = jh.trim();
        if !trimmed.is_empty() {
            push_candidate(PathBuf::from(trimmed), "env");
        }
    }

    let mut candidates: Vec<(PathBuf, &'static str)> = Vec::new();
    let scan_direct = |base: PathBuf, source: &'static str, out: &mut Vec<(PathBuf, &'static str)>| {
        let Ok(entries) = std::fs::read_dir(&base) else {
            return;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() && path.join("bin").join("java.exe").is_file() {
                out.push((path, source));
            }
        }
    };

    if let Some(pf) = env.get("ProgramFiles").map(PathBuf::from) {
        for (rel, source) in [
            ("Java", "program_files"),
            ("Eclipse Adoptium", "program_files"),
            ("Eclipse Foundation", "program_files"),
            ("AdoptOpenJDK", "program_files"),
            ("Zulu", "program_files"),
            ("Amazon Corretto", "program_files"),
            ("BellSoft", "program_files"),
            ("Microsoft", "program_files"),
            ("JetBrains", "program_files"),
        ] {
            scan_direct(pf.join(rel), source, &mut candidates);
        }
    }
    if let Some(pf86) = env.get("ProgramFiles(x86)").map(PathBuf::from) {
        scan_direct(pf86.join("Java"), "program_files_x86", &mut candidates);
    }
    if let Some(local) = env.get("LOCALAPPDATA").map(PathBuf::from) {
        scan_direct(
            local.join("Programs").join("Eclipse Adoptium"),
            "local_app_data",
            &mut candidates,
        );
        scan_direct(local.join("Programs").join("Microsoft"), "local_app_data", &mut candidates);
    }
    if let Some(profile) = env.get("USERPROFILE").map(PathBuf::from) {
        scan_direct(profile.join(".jdks"), "idea_jdks", &mut candidates);
        collect_jdk_homes_in_dir(
            &profile.join(".sdkman").join("candidates").join("java"),
            "sdkman",
            &mut candidates,
        );
        collect_jdk_homes_recursive(&profile.join(".gradle").join("jdks"), 2, "gradle", &mut candidates);
    }

    for (home, source) in candidates {
        push_candidate(home, source);
    }

    found.sort_by(|a, b| {
        b.major
            .cmp(&a.major)
            .then_with(|| b.version.cmp(&a.version))
            .then_with(|| a.vendor.cmp(&b.vendor))
            .then_with(|| a.home.cmp(&b.home))
    });
    found
}

fn split_cli_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;

    for ch in input.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(ch),
            },
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn strip_matching_outer_quotes(s: &str) -> Option<&str> {
    if s.len() >= 2 {
        let bytes = s.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            let inner = &s[1..s.len() - 1];
            if !inner.contains(first as char) {
                return Some(inner);
            }
        }
    }
    None
}

fn find_unquoted_exe_arg_split(expanded: &str) -> Option<(String, Vec<String>)> {
    const EXTS: [&str; 4] = [".exe", ".cmd", ".bat", ".com"];
    let lower = expanded.to_ascii_lowercase();
    let mut candidates: Vec<usize> = Vec::new();

    for ext in EXTS {
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find(ext) {
            let end = search_from + rel + ext.len();
            if let Some(next_ch) = expanded[end..].chars().next() {
                if next_ch.is_whitespace() {
                    candidates.push(end);
                }
            }
            search_from = end;
        }
    }

    if candidates.is_empty() {
        return None;
    }

    candidates.sort_unstable();
    candidates.dedup();

    // Prefer a split boundary whose prefix is an existing executable on disk
    for &idx in &candidates {
        let prefix = expanded[..idx].trim();
        if Path::new(prefix).is_file() {
            let rest = expanded[idx..].trim();
            return Some((prefix.to_string(), split_cli_tokens(rest)));
        }
    }

    let idx = candidates[0];
    let prefix = expanded[..idx].trim();
    let rest = expanded[idx..].trim();
    Some((prefix.to_string(), split_cli_tokens(rest)))
}

/// Parse the user-configured global IDE address/command (supports full `.exe`/`.cmd` paths
/// with spaces, Explorer "Copy as path" quotes, `%VAR%` expansion, and optional CLI flags).
pub fn parse_editor_command(raw: &str, env: &WinEnvMap) -> (String, Vec<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ("code".to_string(), Vec::new());
    }

    let expanded = env.expand_vars(trimmed);
    let expanded = expanded.trim();
    if expanded.is_empty() {
        return ("code".to_string(), Vec::new());
    }

    // 1. Single quoted path (e.g. `"C:\Program Files\Microsoft VS Code\Code.exe"`)
    if let Some(inner) = strip_matching_outer_quotes(expanded) {
        let inner_trimmed = inner.trim();
        if !inner_trimmed.is_empty() {
            return (inner_trimmed.to_string(), Vec::new());
        }
    }

    // 2. Quoted program followed by arguments (e.g. `"C:\...\Code.exe" --new-window`)
    if expanded.starts_with('"') || expanded.starts_with('\'') {
        let tokens = split_cli_tokens(expanded);
        if let Some((first, rest)) = tokens.split_first() {
            return (first.clone(), rest.to_vec());
        }
    }

    // 3. Unquoted path containing separators: never split paths with spaces unless followed by args after `.exe/.cmd/.bat/.com`
    if expanded.contains('\\') || expanded.contains('/') {
        let p = Path::new(expanded);
        if p.is_file() || p.is_dir() {
            return (expanded.to_string(), Vec::new());
        }
        if let Some(split) = find_unquoted_exe_arg_split(expanded) {
            return split;
        }
        return (expanded.to_string(), Vec::new());
    }

    // 4. Bare CLI command name with optional flags (e.g. `code` or `code -n`)
    let tokens = split_cli_tokens(expanded);
    if let Some((first, rest)) = tokens.split_first() {
        (first.clone(), rest.to_vec())
    } else {
        ("code".to_string(), Vec::new())
    }
}

/// Detect whether `exe_path` points to the standalone Antigravity desktop agent app
/// (`Antigravity.exe` with `resources/app.asar` / `resources/bin/language_server.exe`,
/// lacking VS Code's `resources/app/product.json`) rather than Antigravity IDE.
pub fn is_non_ide_antigravity_desktop(exe_path: &Path) -> bool {
    let is_antigravity_exe = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("Antigravity.exe"))
        .unwrap_or(false);
    if !is_antigravity_exe {
        return false;
    }
    let Some(dir) = exe_path.parent() else {
        return false;
    };
    if dir.join("resources").join("app").join("product.json").is_file() {
        return false;
    }
    dir.join("resources").join("app.asar").is_file()
        || dir
            .join("resources")
            .join("bin")
            .join("language_server.exe")
            .is_file()
}

/// Resolve the configured global IDE path/command and append `project_cwd` as target argument.
pub fn resolve_editor_command(
    raw_editor: &str,
    project_cwd: &Path,
    env: &WinEnvMap,
) -> Result<ResolvedCommand, String> {
    resolve_editor_command_for_target(raw_editor, project_cwd, project_cwd, env)
}

/// Resolve the configured global IDE path/command within `work_dir` and append `target_path` (folder or file).
pub fn resolve_editor_command_for_target(
    raw_editor: &str,
    work_dir: &Path,
    target_path: &Path,
    env: &WinEnvMap,
) -> Result<ResolvedCommand, String> {
    let (program, mut args) = parse_editor_command(raw_editor, env);
    let program_path = Path::new(&program);

    #[cfg(unix)]
    if program_path.is_dir() {
        let is_app_bundle = program_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("app"))
            .unwrap_or(false);
        if is_app_bundle {
            let open_bin = PathBuf::from("/usr/bin/open");
            let open_args = vec![
                "-a".to_string(),
                program.clone(),
                target_path.to_string_lossy().to_string(),
            ];
            return Ok(ResolvedCommand {
                application: open_bin,
                command_line: format!("open -a \"{}\" \"{}\"", program, target_path.display()),
                parameters: open_args.join(" "),
                is_batch: false,
                resolved_path: program_path.to_path_buf(),
                args: open_args,
            });
        }
        return Err(format!(
            "配置的 IDE 地址「{}」是一个文件夹，请在「全局设置」中选择具体的 .app 应用程序或可执行文件",
            program
        ));
    }

    #[cfg(windows)]
    if program_path.is_dir() {
        return Err(format!(
            "配置的 IDE 地址「{}」是一个文件夹，请在「全局设置」中选择具体的 .exe / .cmd 可执行文件",
            program
        ));
    }

    args.push(target_path.to_string_lossy().to_string());
    let resolved = resolve_command(&program, &args, work_dir, env).map_err(|e| {
        #[cfg(unix)]
        {
            format!(
                "找不到 IDE 可执行程序「{}」：{}。请点击右上角「设置」在全局设置中配置正确的 IDE 地址",
                program, e
            )
        }
        #[cfg(windows)]
        {
            let _ = &e;
            format!(
                "找不到 IDE 可执行程序「{}」，请点击右上角「设置」在全局设置中配置正确的 IDE 地址",
                program
            )
        }
    })?;

    if is_non_ide_antigravity_desktop(&resolved.resolved_path) {
        let hint = detect_installed_ides()
            .into_iter()
            .find(|ide| ide.name.eq_ignore_ascii_case("Antigravity IDE"))
            .map(|ide| format!("（检测到本机路径：{}）", ide.path))
            .unwrap_or_default();
        return Err(format!(
            "当前配置的「{}」是 Antigravity 桌面客户端，不支持直接打开项目目录；请点击右上角「设置」改选 Antigravity IDE.exe{}",
            resolved.resolved_path.display(),
            hint
        ));
    }

    Ok(resolved)
}

#[cfg(windows)]
fn resolve_gui_exe_from_cli_script(script: &Path, exe_names: &[&str]) -> Option<PathBuf> {
    if exe_names.is_empty() {
        return None;
    }
    let is_exe = script
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false);
    if is_exe {
        return Some(script.to_path_buf());
    }

    let mut cur = script.parent();
    for _ in 0..4 {
        let Some(dir) = cur else {
            break;
        };
        for exe_name in exe_names {
            let candidate = dir.join(exe_name);
            if candidate.is_file() && !is_non_ide_antigravity_desktop(&candidate) {
                return Some(candidate);
            }
        }
        cur = dir.parent();
    }
    None
}

#[cfg(windows)]
fn scan_uninstall_registry_ide_exes() -> Vec<(String, PathBuf)> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn query_string(hkey: HKEY, name: &str) -> Option<String> {
        let wide_name = to_wide(name);
        let mut data_type = REG_VALUE_TYPE(0);
        let mut data_len: u32 = 0;
        let st = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut data_type),
                None,
                Some(&mut data_len),
            )
        };
        if st != ERROR_SUCCESS || (data_type != REG_SZ && data_type != REG_EXPAND_SZ) || data_len == 0
        {
            return None;
        }
        let mut buf = vec![0u8; data_len as usize];
        let st = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut data_type),
                Some(buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if st != ERROR_SUCCESS {
            return None;
        }
        let u16_count = (data_len as usize) / 2;
        let mut wide: Vec<u16> = buf[..u16_count * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        while wide.last() == Some(&0) {
            wide.pop();
        }
        let val = String::from_utf16_lossy(&wide).trim().to_string();
        if val.is_empty() {
            None
        } else {
            Some(val)
        }
    }

    fn parse_display_icon_path(raw: &str) -> Option<PathBuf> {
        let mut s = raw.trim();
        if let Some(comma) = s.rfind(',') {
            if s[comma + 1..].trim().parse::<i32>().is_ok() {
                s = s[..comma].trim();
            }
        }
        let s = s.trim_matches('"').trim();
        if s.is_empty() {
            return None;
        }
        let p = PathBuf::from(s);
        if p.is_file() {
            Some(p)
        } else {
            None
        }
    }

    let mut out = Vec::new();
    let roots = [
        (
            HKEY_CURRENT_USER,
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            "Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        ),
    ];

    for (root, subkey) in roots {
        let sub_w = to_wide(subkey);
        let mut parent = HKEY::default();
        if unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), 0, KEY_READ, &mut parent) }.is_err()
        {
            continue;
        }

        let mut idx = 0u32;
        let mut name_buf = vec![0u16; 256];
        loop {
            let mut name_len = name_buf.len() as u32;
            let st = unsafe {
                RegEnumKeyExW(
                    parent,
                    idx,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            };
            if st == ERROR_NO_MORE_ITEMS {
                break;
            }
            idx += 1;
            if st != ERROR_SUCCESS {
                continue;
            }

            let child_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let child_w = to_wide(&child_name);
            let mut child = HKEY::default();
            if unsafe { RegOpenKeyExW(parent, PCWSTR(child_w.as_ptr()), 0, KEY_READ, &mut child) }
                .is_err()
            {
                continue;
            }

            if let Some(display_name) = query_string(child, "DisplayName") {
                let lower = display_name.to_ascii_lowercase();
                let maybe_ide_name: Option<(&str, &[&str])> =
                    if lower.contains("visual studio code insiders") {
                        Some(("VS Code Insiders", &["Code - Insiders.exe"]))
                    } else if lower.contains("visual studio code") {
                        Some(("VS Code", &["Code.exe"]))
                    } else if lower.contains("antigravity ide") {
                        Some(("Antigravity IDE", &["Antigravity IDE.exe"]))
                    } else if lower == "cursor" || lower.starts_with("cursor ") || lower.starts_with("cursor(") {
                        Some(("Cursor", &["Cursor.exe"]))
                    } else if lower.contains("windsurf") {
                        Some(("Windsurf", &["Windsurf.exe"]))
                    } else if lower == "trae" || lower.starts_with("trae ") {
                        Some(("Trae", &["Trae.exe", "Trae CN.exe"]))
                    } else if lower.contains("webstorm") {
                        Some(("WebStorm", &["bin\\webstorm64.exe"]))
                    } else if lower.contains("intellij idea") {
                        Some(("IntelliJ IDEA", &["bin\\idea64.exe"]))
                    } else if lower.contains("pycharm") {
                        Some(("PyCharm", &["bin\\pycharm64.exe"]))
                    } else if lower.contains("goland") {
                        Some(("GoLand", &["bin\\goland64.exe"]))
                    } else if lower.contains("rustrover") {
                        Some(("RustRover", &["bin\\rustrover64.exe"]))
                    } else if lower.contains("sublime text") {
                        Some(("Sublime Text", &["subl.exe", "sublime_text.exe"]))
                    } else {
                        None
                    };

                if let Some((canonical_name, rel_exes)) = maybe_ide_name {
                    let mut found_exe: Option<PathBuf> = None;
                    if let Some(loc) = query_string(child, "InstallLocation") {
                        let base = PathBuf::from(loc.trim_matches('"').trim());
                        for rel in rel_exes {
                            let cand = base.join(rel);
                            if cand.is_file() {
                                found_exe = Some(cand);
                                break;
                            }
                        }
                    }
                    if found_exe.is_none() {
                        if let Some(icon) = query_string(child, "DisplayIcon") {
                            if let Some(p) = parse_display_icon_path(&icon) {
                                if p.extension()
                                    .and_then(|e| e.to_str())
                                    .map(|e| e.eq_ignore_ascii_case("exe"))
                                    .unwrap_or(false)
                                {
                                    found_exe = Some(p);
                                }
                            }
                        }
                    }
                    if let Some(exe) = found_exe {
                        if !is_non_ide_antigravity_desktop(&exe) {
                            out.push((canonical_name.to_string(), exe));
                        }
                    }
                }
            }

            let _ = unsafe { RegCloseKey(child) };
        }

        let _ = unsafe { RegCloseKey(parent) };
    }

    out
}

/// Probe locally installed IDEs on Windows (common install directories, JetBrains Toolbox,
/// Windows Uninstall registry for custom drives, and fresh PATH).
#[cfg(windows)]
pub fn detect_installed_ides() -> Vec<DetectedIde> {
    let env = build_fresh_project_env(&[], &Default::default(), false);
    let path_var = env.get("Path").unwrap_or("");
    let pathext = env.get("PATHEXT");
    let local_app_data = env.get("LOCALAPPDATA").map(PathBuf::from);
    let program_files = env.get("ProgramFiles").map(PathBuf::from);
    let program_files_x86 = env.get("ProgramFiles(x86)").map(PathBuf::from);
    let registry_ides = scan_uninstall_registry_ide_exes();

    let mut found: Vec<DetectedIde> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();

    let mut push_if_valid = |name: &str, candidate: PathBuf, source: &str| -> bool {
        if !candidate.is_file() || is_non_ide_antigravity_desktop(&candidate) {
            return false;
        }
        let path_str = candidate.to_string_lossy().to_string();
        let norm_path = path_str.to_ascii_lowercase();
        let norm_name = name.to_ascii_lowercase();
        if seen_names.contains(&norm_name) || seen_paths.contains(&norm_path) {
            return true;
        }
        seen_names.insert(norm_name);
        seen_paths.insert(norm_path);
        found.push(DetectedIde {
            name: name.to_string(),
            path: path_str,
            source: source.to_string(),
        });
        true
    };

    let find_in_path = |cmd: &str| -> Option<PathBuf> {
        let cwd = Path::new(".");
        resolve_executable_path(cmd, cwd, path_var, pathext).ok()
    };

    let find_prefixed_subdir_exe =
        |parent: &Path, dir_prefix: &str, rel_exe: &str| -> Option<PathBuf> {
            let entries = std::fs::read_dir(parent).ok()?;
            let prefix_lower = dir_prefix.to_ascii_lowercase();
            let mut dirs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .starts_with(&prefix_lower)
                })
                .map(|e| e.path())
                .collect();
            // Sort descending so newer version folders (e.g. 2025.2 > 2024.3) win
            dirs.sort_by(|a, b| b.cmp(a));
            for d in dirs {
                let exe = d.join(rel_exe);
                if exe.is_file() {
                    return Some(exe);
                }
            }
            None
        };

    // 1. Direct desktop editors (preferring direct GUI `.exe`, including custom-drive PATH / registry resolution)
    type DirectIdeSpec<'a> = (&'a str, &'a [&'a str], &'a [&'a str], &'a [&'a str], &'a [&'a str]);
    let direct_specs: &[DirectIdeSpec<'_>] = &[
        (
            "VS Code",
            &["Programs\\Microsoft VS Code\\Code.exe"],
            &["Microsoft VS Code\\Code.exe"],
            &["code"],
            &["Code.exe"],
        ),
        (
            "VS Code Insiders",
            &["Programs\\Microsoft VS Code Insiders\\Code - Insiders.exe"],
            &["Microsoft VS Code Insiders\\Code - Insiders.exe"],
            &["code-insiders"],
            &["Code - Insiders.exe"],
        ),
        (
            "Cursor",
            &["Programs\\cursor\\Cursor.exe", "cursor\\Cursor.exe"],
            &["cursor\\Cursor.exe"],
            &["cursor"],
            &["Cursor.exe"],
        ),
        (
            "Antigravity IDE",
            &[
                "Programs\\Antigravity IDE\\Antigravity IDE.exe",
                "Programs\\Antigravity\\Antigravity.exe",
            ],
            &["Antigravity IDE\\Antigravity IDE.exe"],
            &["antigravity-ide", "agy-ide", "antigravity"],
            &["Antigravity IDE.exe", "Antigravity.exe"],
        ),
        (
            "Trae",
            &["Programs\\Trae\\Trae.exe", "Programs\\Trae CN\\Trae CN.exe"],
            &["Trae\\Trae.exe", "Trae CN\\Trae CN.exe"],
            &["trae"],
            &["Trae.exe", "Trae CN.exe"],
        ),
        (
            "Windsurf",
            &["Programs\\Windsurf\\Windsurf.exe"],
            &["Windsurf\\Windsurf.exe"],
            &["windsurf"],
            &["Windsurf.exe"],
        ),
        (
            "Zed",
            &["Programs\\Zed\\Zed.exe"],
            &["Zed\\Zed.exe"],
            &["zed"],
            &["Zed.exe"],
        ),
        (
            "Sublime Text",
            &[],
            &["Sublime Text\\subl.exe", "Sublime Text 3\\subl.exe"],
            &["subl"],
            &["subl.exe", "sublime_text.exe"],
        ),
    ];

    for (name, local_rels, pf_rels, path_cmds, gui_exe_names) in direct_specs {
        let mut matched = false;
        if let Some(ref base) = local_app_data {
            for rel in *local_rels {
                if push_if_valid(name, base.join(rel), "detected") {
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            for pf in [&program_files, &program_files_x86].into_iter().flatten() {
                for rel in *pf_rels {
                    if push_if_valid(name, pf.join(rel), "detected") {
                        matched = true;
                        break;
                    }
                }
                if matched {
                    break;
                }
            }
        }
        if !matched {
            for (reg_name, reg_exe) in &registry_ides {
                if reg_name.eq_ignore_ascii_case(name)
                    && push_if_valid(name, reg_exe.clone(), "detected")
                {
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            for cmd in *path_cmds {
                if let Some(resolved) = find_in_path(cmd) {
                    let preferred = resolve_gui_exe_from_cli_script(&resolved, gui_exe_names)
                        .unwrap_or(resolved);
                    if push_if_valid(name, preferred, "path") {
                        break;
                    }
                }
            }
        }
    }

    // 2. JetBrains IDEs (direct install, Toolbox apps, Toolbox scripts, Uninstall registry, PATH)
    let jetbrains_specs: &[(&str, &str, &str, &[&str])] = &[
        ("WebStorm", "WebStorm", "bin\\webstorm64.exe", &["webstorm", "webstorm64"]),
        ("IntelliJ IDEA", "IntelliJ IDEA", "bin\\idea64.exe", &["idea", "idea64"]),
        ("PyCharm", "PyCharm", "bin\\pycharm64.exe", &["pycharm", "pycharm64"]),
        ("GoLand", "GoLand", "bin\\goland64.exe", &["goland", "goland64"]),
        ("RustRover", "RustRover", "bin\\rustrover64.exe", &["rustrover", "rustrover64"]),
        ("PhpStorm", "PhpStorm", "bin\\phpstorm64.exe", &["phpstorm", "phpstorm64"]),
        ("CLion", "CLion", "bin\\clion64.exe", &["clion", "clion64"]),
        ("Rider", "JetBrains Rider", "bin\\rider64.exe", &["rider", "rider64"]),
    ];

    for (name, dir_prefix, rel_exe, cmds) in jetbrains_specs {
        let mut matched = false;
        if let Some(ref base) = local_app_data {
            let local_progs = base.join("Programs");
            if let Some(exe) = find_prefixed_subdir_exe(&local_progs, dir_prefix, rel_exe) {
                matched = push_if_valid(name, exe, "detected");
            }
            if !matched {
                for cmd in *cmds {
                    let script = base
                        .join("JetBrains")
                        .join("Toolbox")
                        .join("scripts")
                        .join(format!("{}.cmd", cmd));
                    if push_if_valid(name, script, "detected") {
                        matched = true;
                        break;
                    }
                }
            }
        }
        if !matched {
            if let Some(ref pf) = program_files {
                let jb_root = pf.join("JetBrains");
                if let Some(exe) = find_prefixed_subdir_exe(&jb_root, dir_prefix, rel_exe) {
                    matched = push_if_valid(name, exe, "detected");
                }
            }
        }
        if !matched {
            for (reg_name, reg_exe) in &registry_ides {
                if reg_name.eq_ignore_ascii_case(name)
                    && push_if_valid(name, reg_exe.clone(), "detected")
                {
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            for cmd in *cmds {
                if let Some(resolved) = find_in_path(cmd) {
                    if push_if_valid(name, resolved, "path") {
                        break;
                    }
                }
            }
        }
    }

    found
}

/// Probe locally installed IDEs on macOS: `/Applications`, `~/Applications`, and fresh PATH.
/// Returns a CLI launcher inside the `.app` bundle when present (e.g. VS Code's `bin/code`),
/// otherwise the `.app` bundle itself (opened via `open -a`).
#[cfg(unix)]
pub fn detect_installed_ides() -> Vec<DetectedIde> {
    let env = build_fresh_project_env(&[], &Default::default(), false);
    let path_var = env.get("PATH").unwrap_or("").to_string();
    let home = std::env::var_os("HOME").map(PathBuf::from);

    let mut app_dirs: Vec<PathBuf> = vec![PathBuf::from("/Applications")];
    if let Some(ref h) = home {
        app_dirs.push(h.join("Applications"));
    }
    // Also probe the system Applications folder for bundled Apple/third-party apps
    app_dirs.push(PathBuf::from("/System/Applications"));

    let mut found: Vec<DetectedIde> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();

    let mut push_if_valid = |name: &str, candidate: PathBuf, source: &str| -> bool {
        let is_app = candidate.is_dir()
            && candidate
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("app"))
                .unwrap_or(false);
        if !is_app && !candidate.is_file() {
            return false;
        }
        let path_str = candidate.to_string_lossy().to_string();
        let norm_name = name.to_ascii_lowercase();
        if seen_names.contains(&norm_name) || seen_paths.contains(&path_str) {
            return true;
        }
        seen_names.insert(norm_name);
        seen_paths.insert(path_str.clone());
        found.push(DetectedIde {
            name: name.to_string(),
            path: path_str,
            source: source.to_string(),
        });
        true
    };

    // (display name, .app bundle name, optional CLI relative to bundle, PATH commands)
    type MacIdeSpec<'a> = (&'a str, &'a str, Option<&'a str>, &'a [&'a str]);
    let specs: &[MacIdeSpec<'_>] = &[
        ("VS Code", "Visual Studio Code.app", Some("Contents/Resources/app/bin/code"), &["code"]),
        ("VS Code Insiders", "Visual Studio Code - Insiders.app", Some("Contents/Resources/app/bin/code"), &["code-insiders"]),
        ("Cursor", "Cursor.app", Some("Contents/Resources/app/bin/cursor"), &["cursor"]),
        ("Antigravity IDE", "Antigravity IDE.app", None, &["antigravity-ide", "agy-ide"]),
        ("Trae", "Trae.app", None, &["trae"]),
        ("Windsurf", "Windsurf.app", Some("Contents/Resources/app/bin/windsurf"), &["windsurf"]),
        ("Zed", "Zed.app", Some("Contents/MacOS/cli"), &["zed"]),
        ("Sublime Text", "Sublime Text.app", Some("Contents/SharedSupport/bin/subl"), &["subl"]),
    ];

    for (name, bundle, cli_rel, path_cmds) in specs {
        let mut matched = false;
        for dir in &app_dirs {
            let app = dir.join(bundle);
            if app.is_dir() {
                let chosen = cli_rel
                    .map(|rel| app.join(rel))
                    .filter(|p| p.is_file())
                    .unwrap_or(app);
                matched = push_if_valid(name, chosen, "detected");
                if matched {
                    break;
                }
            }
        }
        if !matched {
            for cmd in *path_cmds {
                if let Ok(resolved) = which::which_in(cmd, Some(path_var.as_str()), Path::new(".")) {
                    if push_if_valid(name, resolved, "path") {
                        break;
                    }
                }
            }
        }
    }

    // JetBrains IDEs (direct install / Toolbox in ~/Applications)
    let jetbrains: &[(&str, &[&str])] = &[
        ("WebStorm", &["WebStorm.app"]),
        ("IntelliJ IDEA", &["IntelliJ IDEA.app", "IntelliJ IDEA CE.app"]),
        ("PyCharm", &["PyCharm.app", "PyCharm CE.app"]),
        ("GoLand", &["GoLand.app"]),
        ("RustRover", &["RustRover.app"]),
        ("PhpStorm", &["PhpStorm.app"]),
        ("CLion", &["CLion.app"]),
        ("Rider", &["Rider.app"]),
    ];
    for (name, bundles) in jetbrains {
        let mut matched = false;
        for dir in &app_dirs {
            for bundle in *bundles {
                let app = dir.join(bundle);
                if app.is_dir() && push_if_valid(name, app, "detected") {
                    matched = true;
                    break;
                }
            }
            if matched {
                break;
            }
        }
    }

    // Additional macOS-native / niche IDEs (lower priority than mainstream editors above)
    let extra_specs: &[MacIdeSpec<'_>] = &[
        ("OpenIDEA", "OpenIDEA.app", Some("Contents/Resources/bin/openidea"), &["openidea"]),
    ];
    for (name, bundle, cli_rel, path_cmds) in extra_specs {
        let mut matched = false;
        for dir in &app_dirs {
            let app = dir.join(bundle);
            if app.is_dir() {
                let chosen = cli_rel
                    .map(|rel| app.join(rel))
                    .filter(|p| p.is_file())
                    .unwrap_or(app);
                matched = push_if_valid(name, chosen, "detected");
                if matched {
                    break;
                }
            }
        }
        if !matched {
            for cmd in *path_cmds {
                if let Ok(resolved) = which::which_in(cmd, Some(path_var.as_str()), Path::new(".")) {
                    if push_if_valid(name, resolved, "path") {
                        break;
                    }
                }
            }
        }
    }

    found
}

#[cfg(windows)]
fn resolve_cmd_exe(env: &WinEnvMap) -> PathBuf {
    if let Some(comspec) = env.get("COMSPEC") {
        let p = PathBuf::from(comspec);
        if p.is_file() {
            return p;
        }
    }
    if let Some(sys_root) = env.get("SystemRoot") {
        let p = PathBuf::from(sys_root).join("System32").join("cmd.exe");
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("C:\\Windows\\System32\\cmd.exe")
}

/// Build Win32 `lpParameters` (args without `argv[0]`) for direct `.exe` execution.
pub fn build_direct_exe_parameters(args: &[String]) -> Result<String, String> {
    let mut out = String::new();
    for (idx, arg) in args.iter().enumerate() {
        if arg.contains('\0') {
            return Err("命令参数包含非法空字节".into());
        }
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(&quote_win32_arg(arg));
    }
    Ok(out)
}

/// Build Win32 `lpCommandLine` for direct `.exe` execution following `CommandLineToArgvW` rules.
pub fn build_direct_exe_command_line(exe: &Path, args: &[String]) -> Result<String, String> {
    let params = build_direct_exe_parameters(args)?;
    let exe_q = quote_win32_arg(&exe.to_string_lossy());
    if params.is_empty() {
        Ok(exe_q)
    } else {
        Ok(format!("{} {}", exe_q, params))
    }
}

/// Build safe Win32 `lpParameters` for `.cmd` / `.bat` via `cmd.exe`:
/// `/d /s /c ""C:\Program Files\...\tool.cmd" arg1 arg2"`
pub fn build_cmd_batch_parameters(batch_path: &Path, args: &[String]) -> Result<String, String> {
    let batch_str = batch_path.to_string_lossy();
    if batch_str.contains('\r') || batch_str.contains('\n') || batch_str.contains('\0') {
        return Err("批处理路径包含非法控制字符".into());
    }

    let mut inner = String::new();
    // Always wrap batch path in inner double quotes to support paths with spaces like `C:\Program Files`
    inner.push('"');
    inner.push_str(&escape_batch_quoted_segment(&batch_str));
    inner.push('"');

    for arg in args {
        if arg.contains('\r') || arg.contains('\n') || arg.contains('\0') {
            return Err(format!("批处理参数包含非法换行或空字节: {:?}", arg));
        }
        inner.push(' ');
        inner.push_str(&escape_cmd_batch_arg(arg));
    }

    // Outer double quotes required by `cmd.exe /d /s /c "..."` so `/s` strips exactly the outermost pair
    Ok(format!("/d /s /c \"{}\"", inner))
}

/// Build safe Win32 `lpCommandLine` for `.cmd` / `.bat` scripts:
/// `cmd.exe /d /s /c ""C:\Program Files\...\tool.cmd" arg1 arg2"`
/// with strict double outer quotes and batch metacharacter escaping.
pub fn build_cmd_batch_command_line(
    cmd_exe: &Path,
    batch_path: &Path,
    args: &[String],
) -> Result<String, String> {
    let params = build_cmd_batch_parameters(batch_path, args)?;
    Ok(format!(
        "{} {}",
        quote_win32_arg(&cmd_exe.to_string_lossy()),
        params
    ))
}

/// Standard Microsoft C runtime / `CommandLineToArgvW` argument quoting.
pub fn quote_win32_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| c == ' ' || c == '\t' || c == '"' || c == '\n' || c == '\x0b');
    if !needs_quotes {
        return arg.to_string();
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;

    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                // Double all preceding backslashes, then escape the quote itself
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }

    // Double trailing backslashes so they don't escape the closing quote
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

fn escape_batch_quoted_segment(s: &str) -> String {
    s.replace('"', "\"\"")
}

/// Escape an argument passed to a `.cmd` / `.bat` via `cmd.exe /d /s /c "..."`.
/// Protects batch metacharacters (`&`, `|`, `<`, `>`, `(`, `)`, `^`, `;`, `,`, `=`, `!`, `%`)
/// and prevents command injection via embedded quotes.
pub fn escape_cmd_batch_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }

    let has_meta_or_space = arg.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t' | '"' | '&' | '|' | '<' | '>' | '(' | ')' | '^' | '%' | '!' | ';' | ',' | '='
        )
    });

    if !has_meta_or_space {
        return arg.to_string();
    }

    // If the argument has no embedded double quotes and no `%`, wrapping in double quotes
    // neutralizes all cmd.exe shell operators (& | < > ( ) ^ ; , =) cleanly.
    if !arg.contains('"') && !arg.contains('%') && !arg.contains('!') {
        let mut out = String::with_capacity(arg.len() + 2);
        out.push('"');
        let trailing_bs = arg.chars().rev().take_while(|&c| c == '\\').count();
        out.push_str(arg);
        for _ in 0..trailing_bs {
            out.push('\\');
        }
        out.push('"');
        return out;
    }

    // Complex argument with embedded quotes or `%` / `!`:
    // Track cmd.exe quote parity so metacharacters outside quotes are caret-escaped
    // and `%` / `!` cannot expand unintended variables.
    let quoted = quote_win32_arg(arg);
    let mut out = String::with_capacity(quoted.len() + 8);
    let mut in_quotes = false;

    for ch in quoted.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                out.push('"');
            }
            '%' => {
                // Close quote if inside, emit ^%, reopen quote if we were inside
                if in_quotes {
                    out.push_str("\"^%\"");
                } else {
                    out.push_str("^%");
                }
            }
            '&' | '|' | '<' | '>' | '(' | ')' | '^' => {
                if in_quotes {
                    out.push(ch);
                } else {
                    out.push('^');
                    out.push(ch);
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_case_insensitive_env_and_expand_sz() {
        let mut base = WinEnvMap::new();
        base.insert("PATH".into(), "C:\\OldPath".into());
        base.insert("USERPROFILE".into(), "C:\\Users\\Alice".into());
        base.insert("SystemRoot".into(), "C:\\Windows".into());

        let snapshot = RegistryEnvSnapshot {
            hklm: vec![
                RegistryEnvEntry {
                    name: "JAVA_HOME".into(),
                    value: "C:\\Program Files\\Java\\jdk-21".into(),
                    is_expand_sz: false,
                },
                RegistryEnvEntry {
                    name: "Path".into(),
                    value: "%SystemRoot%\\System32;%JAVA_HOME%\\bin;C:\\Shared\\Bin\\".into(),
                    is_expand_sz: true,
                },
            ],
            hkcu: vec![
                RegistryEnvEntry {
                    name: "NVM_SYMLINK".into(),
                    value: "%USERPROFILE%\\nvm\\nodejs".into(),
                    is_expand_sz: true,
                },
                RegistryEnvEntry {
                    name: "PATH".into(),
                    value: "%NVM_SYMLINK%;c:\\shared\\bin;%USERPROFILE%\\.cargo\\bin".into(),
                    is_expand_sz: true,
                },
            ],
        };

        let mut proj_env = BTreeMap::new();
        proj_env.insert("CUSTOM_TOOL".into(), "%JAVA_HOME%\\tools".into());
        proj_env.insert("FORCE_COLOR".into(), "0".into()); // overrides injected FORCE_COLOR

        let merged = build_merged_env(
            base,
            &snapshot,
            &["D:\\Extra\\Bin".into(), "c:\\shared\\bin".into()],
            &proj_env,
            true,
        );

        // No duplicate Path/PATH entries
        let path_keys: Vec<_> = merged
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("path"))
            .collect();
        assert_eq!(path_keys.len(), 1);

        // Chained REG_EXPAND_SZ expansion worked against in-memory dict
        assert_eq!(
            merged.get("NVM_SYMLINK"),
            Some("C:\\Users\\Alice\\nvm\\nodejs")
        );
        assert_eq!(
            merged.get("CUSTOM_TOOL"),
            Some("C:\\Program Files\\Java\\jdk-21\\tools")
        );

        // Exact Path priority: extraPaths -> HKLM -> HKCU with case-insensitive dedup
        let path_val = merged.get("Path").unwrap();
        let parts: Vec<&str> = path_val.split(';').collect();
        assert_eq!(
            parts,
            vec![
                "D:\\Extra\\Bin",
                "c:\\shared\\bin",
                "C:\\Windows\\System32",
                "C:\\Program Files\\Java\\jdk-21\\bin",
                "C:\\Users\\Alice\\nvm\\nodejs",
                "C:\\Users\\Alice\\.cargo\\bin",
            ]
        );

        // Fullstack env injected, project_env overrides FORCE_COLOR
        assert_eq!(merged.get("PYTHONUTF8"), Some("1"));
        assert_eq!(merged.get("PYTHONUNBUFFERED"), Some("1"));
        assert_eq!(merged.get("SPRING_OUTPUT_ANSI_ENABLED"), Some("ALWAYS"));
        assert_eq!(merged.get("FORCE_COLOR"), Some("0"));
    }

    #[test]
    fn test_cmd_batch_double_outer_quotes_and_escaping() {
        let cmd_exe = PathBuf::from("C:\\Windows\\System32\\cmd.exe");
        let batch = PathBuf::from("C:\\Program Files\\nodejs\\pnpm.cmd");
        let args = vec![
            "run".into(),
            "dev".into(),
            "--host".into(),
            "0.0.0.0".into(),
            "--filter".into(),
            "web&admin".into(),
            "dir with spaces".into(),
        ];

        let line = build_cmd_batch_command_line(&cmd_exe, &batch, &args).unwrap();
        assert!(line.starts_with("C:\\Windows\\System32\\cmd.exe /d /s /c \"\"C:\\Program Files\\nodejs\\pnpm.cmd\" "));
        assert!(line.ends_with('"'));
        assert!(line.contains("\"web&admin\""));
        assert!(line.contains("\"dir with spaces\""));

        // Reject newline injection
        let bad = build_cmd_batch_command_line(&cmd_exe, &batch, &["a\ncalc".into()]);
        assert!(bad.is_err());
    }

    #[test]
    fn test_java_dev_profile_args_escaping_for_batch_and_exe() {
        let cmd_exe = PathBuf::from("C:\\Windows\\System32\\cmd.exe");

        // Maven wrapper (.cmd): `=` triggers double-quote wrapping so cmd.exe does not split the flag
        let mvnw = PathBuf::from("D:\\work\\svc\\mvnw.cmd");
        let mvn_line = build_cmd_batch_command_line(
            &cmd_exe,
            &mvnw,
            &[
                "spring-boot:run".into(),
                "-Dspring-boot.run.profiles=dev".into(),
            ],
        )
        .unwrap();
        assert!(mvn_line.contains("spring-boot:run \"-Dspring-boot.run.profiles=dev\""));

        // Gradle wrapper (.bat): `--args=--spring.profiles.active=dev` safely quoted without inner single quotes
        let gradlew = PathBuf::from("D:\\work\\svc\\gradlew.bat");
        let gradle_line = build_cmd_batch_command_line(
            &cmd_exe,
            &gradlew,
            &[
                "bootRun".into(),
                "--no-daemon".into(),
                "--args=--spring.profiles.active=dev".into(),
            ],
        )
        .unwrap();
        assert!(gradle_line.contains("bootRun --no-daemon \"--args=--spring.profiles.active=dev\""));

        // Direct java.exe: preserves exact order `-jar <file> --spring.profiles.active=dev`
        let java_exe = PathBuf::from("C:\\Program Files\\Java\\jdk-21\\bin\\java.exe");
        let java_line = build_direct_exe_command_line(
            &java_exe,
            &[
                "-jar".into(),
                "demo.jar".into(),
                "--spring.profiles.active=dev".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            java_line,
            "\"C:\\Program Files\\Java\\jdk-21\\bin\\java.exe\" -jar demo.jar --spring.profiles.active=dev"
        );
    }

    #[test]
    fn test_parse_editor_command_variants() {
        let mut env = WinEnvMap::new();
        env.insert("LOCALAPPDATA".into(), "C:\\Users\\Alice\\AppData\\Local".into());

        // Empty defaults to `code`
        assert_eq!(parse_editor_command("   ", &env), ("code".into(), vec![]));

        // Bare CLI command and flags
        assert_eq!(parse_editor_command("code", &env), ("code".into(), vec![]));
        assert_eq!(
            parse_editor_command("code -n --reuse-window", &env),
            ("code".into(), vec!["-n".into(), "--reuse-window".into()])
        );

        // Explorer "Copy as path" quoted path with spaces
        assert_eq!(
            parse_editor_command("\"C:\\Program Files\\Microsoft VS Code\\Code.exe\"", &env),
            ("C:\\Program Files\\Microsoft VS Code\\Code.exe".into(), vec![])
        );

        // Quoted path with extra args
        assert_eq!(
            parse_editor_command("\"C:\\Program Files\\Microsoft VS Code\\Code.exe\" -n", &env),
            (
                "C:\\Program Files\\Microsoft VS Code\\Code.exe".into(),
                vec!["-n".into()]
            )
        );

        // Unquoted path with spaces must NOT split on directory spaces
        assert_eq!(
            parse_editor_command("C:\\Program Files\\Microsoft VS Code\\Code.exe", &env),
            ("C:\\Program Files\\Microsoft VS Code\\Code.exe".into(), vec![])
        );

        // Unquoted path with spaces + trailing CLI args after `.exe`
        assert_eq!(
            parse_editor_command("C:\\Program Files\\Microsoft VS Code\\Code.exe --new-window", &env),
            (
                "C:\\Program Files\\Microsoft VS Code\\Code.exe".into(),
                vec!["--new-window".into()]
            )
        );

        // %VAR% expansion
        assert_eq!(
            parse_editor_command("%LOCALAPPDATA%\\Programs\\Microsoft VS Code\\Code.exe", &env),
            (
                "C:\\Users\\Alice\\AppData\\Local\\Programs\\Microsoft VS Code\\Code.exe".into(),
                vec![]
            )
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_resolve_editor_command_rejects_dir_and_resolves_real_exe() {
        let dir = tempfile::tempdir().unwrap();
        let fake_exe = dir.path().join("My IDE.exe");
        std::fs::write(&fake_exe, b"stub").unwrap();
        let proj_dir = dir.path().join("my-app");
        std::fs::create_dir_all(&proj_dir).unwrap();

        let env = WinEnvMap::new();

        // Directory path produces clear error pointing to global settings
        let dir_err = resolve_editor_command(&dir.path().to_string_lossy(), &proj_dir, &env)
            .unwrap_err();
        assert!(dir_err.contains("文件夹"));
        assert!(dir_err.contains("全局设置"));

        // Real unquoted path with spaces resolves cleanly
        let resolved = resolve_editor_command(&fake_exe.to_string_lossy(), &proj_dir, &env)
            .expect("should resolve fake exe with spaces");
        assert_eq!(resolved.application, fake_exe);
        assert!(resolved.command_line.contains(&proj_dir.to_string_lossy().to_string()));
        assert!(!resolved.parameters.contains("My IDE.exe"));
        assert!(resolved.parameters.contains(&proj_dir.to_string_lossy().to_string()));

        // Missing executable produces helpful global-settings guidance
        let missing_err = resolve_editor_command("C:\\NoSuchDir\\NoSuchIde.exe", &proj_dir, &env)
            .unwrap_err();
        assert!(missing_err.contains("全局设置"));
        assert!(missing_err.contains("NoSuchIde.exe"));
    }

    #[cfg(unix)]
    #[test]
    fn test_resolve_editor_command_unix_dir_app_bundle_and_executable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("my-app");
        std::fs::create_dir_all(&proj_dir).unwrap();

        let env = WinEnvMap::new();

        // Plain directory is rejected with guidance pointing to global settings
        let dir_err = resolve_editor_command(&dir.path().to_string_lossy(), &proj_dir, &env)
            .unwrap_err();
        assert!(dir_err.contains("文件夹"));
        assert!(dir_err.contains("全局设置"));

        // Executable with spaces in path resolves cleanly
        let fake_bin = dir.path().join("My IDE");
        std::fs::write(&fake_bin, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let resolved = resolve_editor_command(&fake_bin.to_string_lossy(), &proj_dir, &env)
            .expect("should resolve unix executable with spaces");
        assert_eq!(resolved.application, fake_bin);
        assert_eq!(
            resolved.args.last().map(String::as_str),
            Some(proj_dir.to_string_lossy().as_ref())
        );
        assert!(resolved.command_line.contains(&proj_dir.to_string_lossy().to_string()));

        // Existing file without executable bit produces chmod hint
        let non_exec = dir.path().join("not-exec");
        std::fs::write(&non_exec, b"stub").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        let non_exec_err = resolve_editor_command(&non_exec.to_string_lossy(), &proj_dir, &env)
            .unwrap_err();
        assert!(non_exec_err.contains("chmod +x"), "got: {}", non_exec_err);

        // .app bundle is opened via /usr/bin/open -a <bundle> <target>
        let app_bundle = dir.path().join("Fake.app");
        std::fs::create_dir_all(&app_bundle).unwrap();
        let app_resolved = resolve_editor_command(&app_bundle.to_string_lossy(), &proj_dir, &env)
            .expect("should resolve .app bundle");
        assert_eq!(app_resolved.application, PathBuf::from("/usr/bin/open"));
        assert_eq!(app_resolved.args[0], "-a");
        assert_eq!(app_resolved.args[1], app_bundle.to_string_lossy());
        assert_eq!(app_resolved.args[2], proj_dir.to_string_lossy());

        // Missing executable produces helpful global-settings guidance
        let missing_err = resolve_editor_command("/NoSuchDir/NoSuchIde", &proj_dir, &env)
            .unwrap_err();
        assert!(missing_err.contains("全局设置"));
        assert!(missing_err.contains("NoSuchIde"));
    }

    #[cfg(unix)]
    #[test]
    fn test_resolve_command_unix_falls_back_to_corepack_for_pnpm_and_yarn() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let corepack = bin_dir.join("corepack");
        std::fs::write(&corepack, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&corepack, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut env = WinEnvMap::new();
        env.insert("PATH".into(), bin_dir.to_string_lossy().to_string());

        let resolved = resolve_command("pnpm", &["run".into(), "dev".into()], dir.path(), &env)
            .expect("pnpm should resolve through corepack");
        assert_eq!(resolved.application, corepack);
        assert_eq!(resolved.args, vec!["pnpm", "run", "dev"]);

        let yarn = resolve_command("yarn", &["install".into()], dir.path(), &env)
            .expect("yarn should resolve through corepack");
        assert_eq!(yarn.application, corepack);
        assert_eq!(yarn.args, vec!["yarn", "install"]);

        // Non-manager commands still fail with a clear error instead of using corepack
        assert!(resolve_command("definitely-missing-bin", &[], dir.path(), &env).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn test_resolve_command_unix_falls_back_to_bundled_maven() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let make_mvn = |dist: &str, hash: &str| -> PathBuf {
            let bin = home
                .join(".m2")
                .join("wrapper")
                .join("dists")
                .join(dist)
                .join(hash)
                .join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let mvn = bin.join("mvn");
            std::fs::write(&mvn, b"#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&mvn, std::fs::Permissions::from_mode(0o755)).unwrap();
            mvn
        };
        let old = make_mvn("apache-maven-3.9.16", "aaaa1111");
        let newest = make_mvn("apache-maven-3.10.0", "bbbb2222");

        let mut env = WinEnvMap::new();
        env.insert("PATH".into(), String::new());
        env.insert("HOME".into(), home.to_string_lossy().to_string());

        let resolved = resolve_command("mvn", &["-v".into()], dir.path(), &env)
            .expect("mvn should resolve from maven wrapper dists");
        assert_eq!(resolved.application, newest);
        assert_eq!(resolved.args, vec!["-v"]);
        assert_ne!(resolved.application, old);
        assert_eq!(maven_dir_version_key(&newest), (3, 10, 0));
        assert_eq!(maven_dir_version_key(&old), (3, 9, 16));
    }

    #[cfg(windows)]
    #[test]
    fn test_antigravity_desktop_rejection_and_cli_to_gui_resolution() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Standalone Antigravity desktop client (has resources/app.asar, no resources/app/product.json)
        let desktop_dir = dir.path().join("antigravity");
        std::fs::create_dir_all(desktop_dir.join("resources").join("bin")).unwrap();
        let desktop_exe = desktop_dir.join("Antigravity.exe");
        std::fs::write(&desktop_exe, b"stub").unwrap();
        std::fs::write(desktop_dir.join("resources").join("app.asar"), b"stub").unwrap();
        assert!(is_non_ide_antigravity_desktop(&desktop_exe));

        let proj_dir = dir.path().join("web-app");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let err = resolve_editor_command(&desktop_exe.to_string_lossy(), &proj_dir, &WinEnvMap::new())
            .unwrap_err();
        assert!(err.contains("Antigravity 桌面客户端"));
        assert!(err.contains("Antigravity IDE"));

        // 2. Real Antigravity IDE (`bin/antigravity-ide.cmd` resolves up to `Antigravity IDE.exe`)
        let ide_dir = dir.path().join("Antigravity IDE");
        std::fs::create_dir_all(ide_dir.join("bin")).unwrap();
        std::fs::create_dir_all(ide_dir.join("resources").join("app")).unwrap();
        let ide_exe = ide_dir.join("Antigravity IDE.exe");
        let ide_cmd = ide_dir.join("bin").join("antigravity-ide.cmd");
        std::fs::write(&ide_exe, b"stub").unwrap();
        std::fs::write(&ide_cmd, b"@echo off").unwrap();
        std::fs::write(ide_dir.join("resources").join("app").join("product.json"), b"{}").unwrap();
        assert!(!is_non_ide_antigravity_desktop(&ide_exe));
        assert_eq!(
            resolve_gui_exe_from_cli_script(&ide_cmd, &["Antigravity IDE.exe"]),
            Some(ide_exe)
        );

        // 3. Cursor CLI (`resources/app/bin/cursor.cmd` resolves 3 levels up to `Cursor.exe`)
        let cursor_dir = dir.path().join("cursor");
        std::fs::create_dir_all(cursor_dir.join("resources").join("app").join("bin")).unwrap();
        let cursor_exe = cursor_dir.join("Cursor.exe");
        let cursor_cmd = cursor_dir.join("resources").join("app").join("bin").join("cursor.cmd");
        std::fs::write(&cursor_exe, b"stub").unwrap();
        std::fs::write(&cursor_cmd, b"@echo off").unwrap();
        assert_eq!(
            resolve_gui_exe_from_cli_script(&cursor_cmd, &["Cursor.exe"]),
            Some(cursor_exe)
        );

        // 4. Case-insensitive env removal strips ELECTRON_RUN_AS_NODE
        let mut env = WinEnvMap::new();
        env.insert("electron_run_as_node".into(), "1".into());
        assert_eq!(env.remove("ELECTRON_RUN_AS_NODE").as_deref(), Some("1"));
        assert!(env.get("ELECTRON_RUN_AS_NODE").is_none());
    }

    #[test]
    fn test_jdk_major_and_release_parsing() {
        assert_eq!(jdk_major_from_version("21.0.12.1"), 21);
        assert_eq!(jdk_major_from_version("1.8.0_512"), 8);
        assert_eq!(jdk_major_from_version("17"), 17);
        assert_eq!(jdk_major_from_version("junk"), 0);
        assert_eq!(normalize_jdk_arch("aarch64"), "arm64");
        assert_eq!(normalize_jdk_arch("x86_64"), "x64");

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("release"),
            "IMPLEMENTOR=\"Microsoft\"\nJAVA_VERSION=\"21.0.12.1\"\nOS_ARCH=\"aarch64\"\n",
        )
        .unwrap();
        let meta = parse_jdk_release_file(dir.path());
        assert_eq!(meta.version.as_deref(), Some("21.0.12.1"));
        assert_eq!(meta.vendor.as_deref(), Some("Microsoft"));
        assert_eq!(meta.arch.as_deref(), Some("aarch64"));
    }

    #[test]
    fn test_parse_java_home_list_line() {
        let line = r#"    21.0.12.1 (arm64) "Microsoft" - "OpenJDK 21.0.12.1" /Users/ch/Library/Java/JavaVirtualMachines/ms-21.0.12.1/Contents/Home"#;
        let parsed = parse_java_home_list_line(line).unwrap();
        assert_eq!(parsed.0, "21.0.12.1");
        assert_eq!(parsed.1, "arm64");
        assert_eq!(parsed.2, "Microsoft");
        assert_eq!(
            parsed.3,
            "/Users/ch/Library/Java/JavaVirtualMachines/ms-21.0.12.1/Contents/Home"
        );
        assert!(parse_java_home_list_line("Matching Java Virtual Machines (3):").is_none());
        assert!(parse_java_home_list_line("/usr/libexec/java_home -V").is_none());
    }

    #[test]
    fn test_build_detected_jdk_validates_java_binary() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("jdk");
        std::fs::create_dir_all(home.join("bin")).unwrap();
        let missing = build_detected_jdk(&home, "test", None, None, None);
        assert!(missing.is_none());

        std::fs::write(home.join("bin").join(jdk_java_binary_name()), b"stub").unwrap();
        std::fs::write(
            home.join("release"),
            "JAVA_VERSION=\"17.0.9\"\nIMPLEMENTOR=\"Eclipse Adoptium\"\nOS_ARCH=\"x86_64\"\n",
        )
        .unwrap();
        let jdk = build_detected_jdk(&home, "test", None, None, None).unwrap();
        assert_eq!(jdk.version, "17.0.9");
        assert_eq!(jdk.major, 17);
        assert_eq!(jdk.vendor, "Eclipse Adoptium");
        assert_eq!(jdk.arch, "x64");
        assert_eq!(jdk.source, "test");

        // Falls back to hints when release file is absent
        let home2 = dir.path().join("jdk2");
        std::fs::create_dir_all(home2.join("bin")).unwrap();
        std::fs::write(home2.join("bin").join(jdk_java_binary_name()), b"stub").unwrap();
        let hinted = build_detected_jdk(&home2, "java_home", Some("1.8.0_512"), Some("Azul"), Some("arm64")).unwrap();
        assert_eq!(hinted.version, "1.8.0_512");
        assert_eq!(hinted.major, 8);
        assert_eq!(hinted.vendor, "Azul");
        assert_eq!(hinted.arch, "arm64");
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_project_java_home_prepends_bin_to_path() {
        let mut base = WinEnvMap::new();
        base.insert("PATH".into(), "/usr/bin:/bin".into());
        let snapshot = RegistryEnvSnapshot {
            hklm: vec![RegistryEnvEntry {
                name: "PATH".into(),
                value: "/usr/local/bin:/usr/bin".into(),
                is_expand_sz: false,
            }],
            hkcu: vec![],
        };
        let mut proj_env = BTreeMap::new();
        proj_env.insert(
            "JAVA_HOME".into(),
            "/Library/Java/JavaVirtualMachines/ms-21/Contents/Home".into(),
        );
        let merged = build_merged_env_unix(base, &snapshot, &["/opt/extra/bin".into()], &proj_env, false);
        let parts: Vec<&str> = merged.get("PATH").unwrap().split(':').collect();
        assert_eq!(parts[0], "/Library/Java/JavaVirtualMachines/ms-21/Contents/Home/bin");
        assert_eq!(parts[1], "/opt/extra/bin");
        assert_eq!(parts[2], "/usr/local/bin");
        assert_eq!(merged.get("JAVA_HOME"), Some("/Library/Java/JavaVirtualMachines/ms-21/Contents/Home"));

        // Without a project JAVA_HOME override, PATH stays untouched
        let merged_plain = build_merged_env_unix(WinEnvMap::new(), &snapshot, &[], &BTreeMap::new(), false);
        assert_eq!(merged_plain.get("PATH").unwrap().split(':').next(), Some("/usr/local/bin"));
    }

    #[test]
    fn test_detect_installed_jdks_entries_are_valid_and_sorted() {
        let jdks = detect_installed_jdks();
        for jdk in &jdks {
            assert!(!jdk.home.is_empty());
            assert!(!jdk.version.is_empty());
            assert!(!jdk.vendor.is_empty());
            assert!(jdk.major > 0 || jdk.version == "unknown");
            println!(
                "jdk: major={} version={} vendor={} arch={} source={} home={}",
                jdk.major, jdk.version, jdk.vendor, jdk.arch, jdk.source, jdk.home
            );
        }
        assert!(jdks.windows(2).all(|w| w[0].major >= w[1].major));
    }
}
