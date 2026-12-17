use crate::config::StopCommand;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptOption {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedProject {
    pub name: String,
    pub cwd: String,
    pub project_type: String,
    pub detected_manager: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    pub stop_command: Option<StopCommand>,
    pub expected_port: Option<u16>,
    pub available_scripts: Vec<ScriptOption>,
    /// Java major version declared by Maven/Gradle project files (e.g. 21), used to
    /// pre-select a matching local JDK when the project has no JAVA_HOME override yet.
    #[serde(default)]
    pub suggested_java_major: Option<u32>,
}

const MAX_MONOREPO_UPWARD_DEPTH: usize = 4;

const MAVEN_DEV_PROFILE_ARG: &str = "-Dspring-boot.run.profiles=dev";
const JVM_DEV_PROFILE_ARG: &str = "-Dspring.profiles.active=dev";
const GRADLE_DEV_PROFILE_ARG: &str = "--args=--spring.profiles.active=dev";
const SPRING_APP_DEV_PROFILE_ARG: &str = "--spring.profiles.active=dev";

/// Inspect a project directory and detect stack, package manager (with Monorepo upward lockfile search),
/// default launch/stop commands, available scripts, and inferred expected port.
pub fn scan_project_dir(path: &Path) -> Result<ScannedProject, String> {
    if !path.exists() {
        return Err(format!("目录不存在: {}", path.display()));
    }
    if !path.is_dir() {
        return Err(format!("路径不是文件夹: {}", path.display()));
    }

    let canonical = fs::canonicalize(path)
        .map(|p| strip_win_verbatim_prefix(&p))
        .unwrap_or_else(|_| path.to_path_buf());
    let cwd = canonical.to_string_lossy().to_string();
    let fallback_name = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("project")
        .to_string();

    let has_compose = find_compose_file(&canonical).is_some();

    // 1. Node.js / Frontend / Full-stack (package.json)
    if canonical.join("package.json").is_file() {
        let mut scanned = scan_node_project(&canonical, &cwd, &fallback_name);
        if has_compose {
            scanned.available_scripts.push(ScriptOption {
                name: "docker:up".into(),
                command: "docker".into(),
                args: vec!["compose".into(), "up".into()],
                preview: "docker compose up".into(),
            });
        }
        return Ok(scanned);
    }

    // 2. Rust (Cargo.toml)
    if canonical.join("Cargo.toml").is_file() {
        return Ok(scan_rust_project(&canonical, &cwd, &fallback_name));
    }

    // 3. Go (go.mod)
    if canonical.join("go.mod").is_file() {
        return Ok(scan_go_project(&canonical, &cwd, &fallback_name));
    }

    // 4. Java Maven (pom.xml)
    if canonical.join("pom.xml").is_file() {
        return Ok(scan_maven_project(&canonical, &cwd, &fallback_name));
    }

    // 5. Java/Kotlin Gradle (build.gradle / build.gradle.kts)
    if canonical.join("build.gradle").is_file() || canonical.join("build.gradle.kts").is_file() {
        return Ok(scan_gradle_project(&canonical, &cwd, &fallback_name));
    }

    // 6. Python (uv.lock / pyproject.toml / requirements.txt / manage.py)
    if canonical.join("uv.lock").is_file()
        || canonical.join("pyproject.toml").is_file()
        || canonical.join("requirements.txt").is_file()
        || canonical.join("manage.py").is_file()
    {
        return Ok(scan_python_project(&canonical, &cwd, &fallback_name));
    }

    // 7. Docker Compose (compose.yaml / docker-compose.yml)
    if has_compose {
        return Ok(scan_docker_compose(&cwd, &fallback_name));
    }

    // 8. Standalone runnable Java JAR directory
    let runnable_jars = find_runnable_jars(&canonical);
    if !runnable_jars.is_empty() {
        return Ok(scan_java_jar_project(
            &canonical,
            &cwd,
            &fallback_name,
            runnable_jars,
        ));
    }

    // Unknown generic project fallback
    Ok(ScannedProject {
        name: fallback_name,
        cwd,
        project_type: "unknown".into(),
        detected_manager: None,
        command: String::new(),
        args: Vec::new(),
        stop_command: None,
        expected_port: None,
        available_scripts: Vec::new(),
        suggested_java_major: None,
    })
}

#[cfg(windows)]
fn maven_wrapper_name() -> &'static str {
    "mvnw.cmd"
}
#[cfg(unix)]
fn maven_wrapper_name() -> &'static str {
    "mvnw"
}

#[cfg(windows)]
fn gradle_wrapper_name() -> &'static str {
    "gradlew.bat"
}
#[cfg(unix)]
fn gradle_wrapper_name() -> &'static str {
    "gradlew"
}

/// Join a relative path with the native separator (used for displayed `java -jar` args).
fn rel_join(a: &str, b: &str) -> String {
    if cfg!(windows) {
        format!("{}\\{}", a, b)
    } else {
        format!("{}/{}", a, b)
    }
}

fn strip_win_verbatim_prefix(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(stripped) = s.strip_prefix("\\\\?\\UNC\\") {
        PathBuf::from(format!("\\\\{}", stripped))
    } else if let Some(stripped) = s.strip_prefix("\\\\?\\") {
        PathBuf::from(stripped)
    } else {
        p.to_path_buf()
    }
}

fn find_compose_file(dir: &Path) -> Option<PathBuf> {
    for name in [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yml",
        "docker-compose.yaml",
    ] {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Detect Node package manager with Monorepo upward lockfile traversal:
/// Checks local lockfiles -> `packageManager` field -> walks up parent directories (max 4 levels,
/// stopping at and including any directory containing `.git`).
pub fn detect_node_package_manager(dir: &Path, pkg_manager_field: Option<&str>) -> String {
    // Step 1: check current directory lockfiles first
    if let Some(pm) = detect_lockfile_in_dir(dir) {
        return pm.to_string();
    }

    // Step 2: check `packageManager` field in package.json (e.g., "pnpm@9.1.0")
    if let Some(pm_field) = pkg_manager_field {
        let lower = pm_field.trim().to_ascii_lowercase();
        if lower.starts_with("pnpm") {
            return "pnpm".into();
        }
        if lower.starts_with("yarn") {
            return "yarn".into();
        }
        if lower.starts_with("bun") {
            return "bun".into();
        }
        if lower.starts_with("npm") {
            return "npm".into();
        }
    }

    // Step 3: if current directory itself is a `.git` root, do not escape above it
    if dir.join(".git").exists() {
        return "npm".into();
    }

    // Step 4: walk upward up to MAX_MONOREPO_UPWARD_DEPTH (4) levels, stopping upon encountering `.git`
    let mut current = dir.to_path_buf();
    for _depth in 1..=MAX_MONOREPO_UPWARD_DEPTH {
        let Some(parent) = current.parent() else {
            break;
        };
        if let Some(pm) = detect_lockfile_in_dir(parent) {
            return pm.to_string();
        }
        if parent.join(".git").exists() {
            break;
        }
        current = parent.to_path_buf();
    }

    "npm".into()
}

fn detect_lockfile_in_dir(dir: &Path) -> Option<&'static str> {
    if dir.join("pnpm-lock.yaml").is_file() {
        return Some("pnpm");
    }
    if dir.join("yarn.lock").is_file() {
        return Some("yarn");
    }
    if dir.join("bun.lock").is_file() || dir.join("bun.lockb").is_file() {
        return Some("bun");
    }
    if dir.join("package-lock.json").is_file() {
        return Some("npm");
    }
    None
}

fn scan_node_project(dir: &Path, cwd: &str, fallback_name: &str) -> ScannedProject {
    let raw = fs::read_to_string(dir.join("package.json")).unwrap_or_default();
    let json: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);

    let name = json
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_name.to_string());

    let pkg_manager_field = json.get("packageManager").and_then(|v| v.as_str());
    let pm = detect_node_package_manager(dir, pkg_manager_field);

    let mut scripts: Vec<(String, String)> = Vec::new();
    if let Some(obj) = json.get("scripts").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(cmd_str) = v.as_str() {
                scripts.push((k.clone(), cmd_str.to_string()));
            }
        }
    }

    let available_scripts: Vec<ScriptOption> = scripts
        .iter()
        .map(|(script_name, body)| ScriptOption {
            name: script_name.clone(),
            command: pm.clone(),
            args: vec!["run".into(), script_name.clone()],
            preview: format!("{} run {}  ({})", pm, script_name, body),
        })
        .collect();

    // Pick best default dev script
    let preferred_order = ["dev", "start:dev", "serve", "start", "watch"];
    let chosen = preferred_order
        .iter()
        .find_map(|p| scripts.iter().find(|(k, _)| k == p))
        .or_else(|| scripts.first());

    let (args, chosen_body) = match chosen {
        Some((script_name, body)) => (vec!["run".into(), script_name.clone()], body.as_str()),
        None => (vec!["run".into(), "dev".into()], ""),
    };

    let expected_port = infer_node_port(chosen_body, &json);

    ScannedProject {
        name,
        cwd: cwd.to_string(),
        project_type: "node".into(),
        detected_manager: Some(pm.clone()),
        command: pm,
        args,
        stop_command: None,
        expected_port,
        available_scripts,
        suggested_java_major: None,
    }
}

fn infer_node_port(script_body: &str, pkg_json: &serde_json::Value) -> Option<u16> {
    if let Some(p) = extract_port_flag(script_body) {
        return Some(p);
    }

    let lower = script_body.to_ascii_lowercase();
    if lower.contains("tauri") {
        return Some(1420);
    }
    if lower.contains("vite") {
        return Some(5173);
    }
    if lower.contains("next") || lower.contains("nuxt") || lower.contains("react-scripts") {
        return Some(3000);
    }
    if lower.contains("astro") {
        return Some(4321);
    }
    if lower.contains("ng serve") {
        return Some(4200);
    }
    if lower.contains("webpack") || lower.contains("vue-cli-service") {
        return Some(8080);
    }

    // Check dependencies as secondary hint
    let has_dep = |dep: &str| {
        pkg_json
            .get("dependencies")
            .and_then(|d| d.get(dep))
            .is_some()
            || pkg_json
                .get("devDependencies")
                .and_then(|d| d.get(dep))
                .is_some()
    };

    if has_dep("vite") {
        return Some(5173);
    }
    if has_dep("next") || has_dep("nuxt") {
        return Some(3000);
    }
    if has_dep("astro") {
        return Some(4321);
    }
    None
}

fn extract_port_flag(script: &str) -> Option<u16> {
    static PORT_RE: OnceLock<Regex> = OnceLock::new();
    let re = PORT_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:--port(?:\s+|=)|-p\s+|PORT=)(\d{2,5})").unwrap()
    });
    re.captures(script)
        .and_then(|cap| cap.get(1))
        .and_then(|m| m.as_str().parse::<u16>().ok())
}

fn scan_rust_project(dir: &Path, cwd: &str, fallback_name: &str) -> ScannedProject {
    let raw = fs::read_to_string(dir.join("Cargo.toml")).unwrap_or_default();
    let name = extract_toml_package_name(&raw).unwrap_or_else(|| fallback_name.to_string());

    let available_scripts = vec![
        ScriptOption {
            name: "cargo run".into(),
            command: "cargo".into(),
            args: vec!["run".into()],
            preview: "cargo run".into(),
        },
        ScriptOption {
            name: "cargo run --release".into(),
            command: "cargo".into(),
            args: vec!["run".into(), "--release".into()],
            preview: "cargo run --release".into(),
        },
        ScriptOption {
            name: "cargo watch".into(),
            command: "cargo".into(),
            args: vec!["watch".into(), "-x".into(), "run".into()],
            preview: "cargo watch -x run".into(),
        },
    ];

    ScannedProject {
        name,
        cwd: cwd.to_string(),
        project_type: "rust".into(),
        detected_manager: Some("cargo".into()),
        command: "cargo".into(),
        args: vec!["run".into()],
        stop_command: None,
        expected_port: None,
        available_scripts,
        suggested_java_major: None,
    }
}

fn extract_toml_package_name(raw: &str) -> Option<String> {
    let mut in_package = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = trimmed.strip_prefix("name") {
                let rest = rest.trim();
                if let Some(val) = rest.strip_prefix('=') {
                    let v = val.trim().trim_matches('"').trim_matches('\'');
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

fn scan_go_project(dir: &Path, cwd: &str, fallback_name: &str) -> ScannedProject {
    let raw = fs::read_to_string(dir.join("go.mod")).unwrap_or_default();
    let name = raw
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix("module ")
                .map(|m| m.trim().rsplit('/').next().unwrap_or(fallback_name).to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_name.to_string());

    let available_scripts = vec![
        ScriptOption {
            name: "go run .".into(),
            command: "go".into(),
            args: vec!["run".into(), ".".into()],
            preview: "go run .".into(),
        },
        ScriptOption {
            name: "air (hot reload)".into(),
            command: "air".into(),
            args: vec![],
            preview: "air".into(),
        },
    ];

    ScannedProject {
        name,
        cwd: cwd.to_string(),
        project_type: "go".into(),
        detected_manager: Some("go".into()),
        command: "go".into(),
        args: vec!["run".into(), ".".into()],
        stop_command: None,
        expected_port: None,
        available_scripts,
        suggested_java_major: None,
    }
}

fn has_spring_config_files(dir: &Path) -> bool {
    const CONFIG_NAMES: &[&str] = &[
        "application.yml",
        "application.yaml",
        "application.properties",
        "application-dev.yml",
        "application-dev.yaml",
        "application-dev.properties",
        "application-local.yml",
        "application-local.yaml",
        "application-local.properties",
        "bootstrap.yml",
        "bootstrap.yaml",
        "bootstrap.properties",
    ];
    let search_dirs = [
        dir.join("src").join("main").join("resources"),
        dir.to_path_buf(),
        dir.join("config"),
    ];
    search_dirs
        .iter()
        .any(|base| CONFIG_NAMES.iter().any(|name| base.join(name).is_file()))
}

fn find_runnable_jars(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    const EXCLUDED_SUFFIXES: &[&str] = &[
        "-sources.jar",
        "-javadoc.jar",
        "-tests.jar",
        "-test-sources.jar",
        "-plain.jar",
        "-original.jar",
    ];
    let mut jars: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".jar")
                || EXCLUDED_SUFFIXES
                    .iter()
                    .any(|suffix| lower.ends_with(suffix))
            {
                return None;
            }
            Some(name)
        })
        .collect();
    jars.sort_by_key(|name| name.to_ascii_lowercase());
    jars
}

/// Infer the Java major version declared by Maven (`pom.xml`) or Gradle build files.
fn detect_java_major_in_dir(dir: &Path) -> Option<u32> {
    if let Ok(raw) = fs::read_to_string(dir.join("pom.xml")) {
        let patterns = [
            r"<java\.version>\s*([0-9]+(?:\.[0-9_]+)*)\s*</java\.version>",
            r"<maven\.compiler\.(?:source|target|release)>\s*([0-9]+(?:\.[0-9_]+)*)\s*</maven\.compiler\.(?:source|target|release)>",
            r"<release>\s*([0-9]+)\s*</release>",
            r"<source>\s*([0-9]+)\s*</source>",
        ];
        for pattern in patterns {
            if let Ok(re) = Regex::new(pattern) {
                if let Some(caps) = re.captures(&raw) {
                    if let Some(m) = caps.get(1) {
                        let major = crate::env_win::jdk_major_from_version(m.as_str());
                        if major > 0 {
                            return Some(major);
                        }
                    }
                }
            }
        }
    }
    for file in ["build.gradle", "build.gradle.kts"] {
        let Ok(raw) = fs::read_to_string(dir.join(file)) else {
            continue;
        };
        let patterns = [
            r"JavaLanguageVersion\.of\(\s*([0-9]+)\s*\)",
            r"jvmToolchain\(\s*([0-9]+)\s*\)",
            r"JavaVersion\.VERSION_(?:1_)?([0-9]+)",
            r#"sourceCompatibility\s*=\s*['"]?(?:1\.)?([0-9]+)"#,
            r#"targetCompatibility\s*=\s*['"]?(?:1\.)?([0-9]+)"#,
        ];
        for pattern in patterns {
            if let Ok(re) = Regex::new(pattern) {
                if let Some(caps) = re.captures(&raw) {
                    if let Some(m) = caps.get(1) {
                        if let Ok(major) = m.as_str().parse::<u32>() {
                            if major > 0 {
                                return Some(major);
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn scan_maven_project(dir: &Path, cwd: &str, fallback_name: &str) -> ScannedProject {
    let raw = fs::read_to_string(dir.join("pom.xml")).unwrap_or_default();
    let raw_lower = raw.to_ascii_lowercase();
    let is_spring = raw_lower.contains("spring-boot")
        || raw_lower.contains("org.springframework.boot")
        || has_spring_config_files(dir);
    let wrapper = find_wrapper_upward(dir, maven_wrapper_name());
    let command = wrapper
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "mvn".into());
    let manager = if wrapper.is_some() { "mvnw" } else { "mvn" };

    let spring_boot_args = vec!["spring-boot:run".into(), MAVEN_DEV_PROFILE_ARG.into()];
    let exec_java_args = if is_spring {
        vec!["exec:java".into(), JVM_DEV_PROFILE_ARG.into()]
    } else {
        vec!["exec:java".into()]
    };

    let args = if is_spring {
        spring_boot_args.clone()
    } else {
        exec_java_args.clone()
    };

    let mut available_scripts = vec![
        ScriptOption {
            name: "spring-boot:run (dev)".into(),
            command: command.clone(),
            args: spring_boot_args.clone(),
            preview: format!("{} {}", command, spring_boot_args.join(" ")),
        },
        ScriptOption {
            name: if is_spring {
                "exec:java (dev)".into()
            } else {
                "exec:java".into()
            },
            command: command.clone(),
            args: exec_java_args.clone(),
            preview: format!("{} {}", command, exec_java_args.join(" ")),
        },
    ];

    if let Some(jar_name) = find_runnable_jars(&dir.join("target")).into_iter().next() {
        let rel_jar = rel_join("target", &jar_name);
        let jar_args = vec![
            "-jar".into(),
            rel_jar,
            SPRING_APP_DEV_PROFILE_ARG.into(),
        ];
        available_scripts.push(ScriptOption {
            name: "java -jar (dev)".into(),
            command: "java".into(),
            args: jar_args.clone(),
            preview: format!("java {}", jar_args.join(" ")),
        });
    }

    ScannedProject {
        name: fallback_name.to_string(),
        cwd: cwd.to_string(),
        project_type: "maven".into(),
        detected_manager: Some(manager.into()),
        command,
        args,
        stop_command: None,
        expected_port: if is_spring { Some(8080) } else { None },
        available_scripts,
        suggested_java_major: detect_java_major_in_dir(dir),
    }
}

fn scan_gradle_project(dir: &Path, cwd: &str, fallback_name: &str) -> ScannedProject {
    let gradle_file = if dir.join("build.gradle.kts").is_file() {
        dir.join("build.gradle.kts")
    } else {
        dir.join("build.gradle")
    };
    let raw = fs::read_to_string(gradle_file).unwrap_or_default();
    let raw_lower = raw.to_ascii_lowercase();
    let is_spring = raw_lower.contains("spring-boot")
        || raw_lower.contains("org.springframework.boot")
        || has_spring_config_files(dir);

    let wrapper = find_wrapper_upward(dir, gradle_wrapper_name());
    let command = wrapper
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "gradle".into());
    let manager = if wrapper.is_some() {
        "gradlew"
    } else {
        "gradle"
    };

    // Always append --no-daemon so JVM stays inside DevDeck's Job Object!
    let boot_run_args = vec![
        "bootRun".into(),
        "--no-daemon".into(),
        GRADLE_DEV_PROFILE_ARG.into(),
    ];
    let run_args = if is_spring {
        vec![
            "run".into(),
            "--no-daemon".into(),
            GRADLE_DEV_PROFILE_ARG.into(),
        ]
    } else {
        vec!["run".into(), "--no-daemon".into()]
    };

    let args = if is_spring {
        boot_run_args.clone()
    } else {
        run_args.clone()
    };

    let mut available_scripts = vec![
        ScriptOption {
            name: "bootRun (dev)".into(),
            command: command.clone(),
            args: boot_run_args.clone(),
            preview: format!("{} {}", command, boot_run_args.join(" ")),
        },
        ScriptOption {
            name: if is_spring {
                "run (dev)".into()
            } else {
                "run --no-daemon".into()
            },
            command: command.clone(),
            args: run_args.clone(),
            preview: format!("{} {}", command, run_args.join(" ")),
        },
    ];

    if let Some(jar_name) = find_runnable_jars(&dir.join("build").join("libs"))
        .into_iter()
        .next()
    {
        let rel_jar = rel_join(&rel_join("build", "libs"), &jar_name);
        let jar_args = vec![
            "-jar".into(),
            rel_jar,
            SPRING_APP_DEV_PROFILE_ARG.into(),
        ];
        available_scripts.push(ScriptOption {
            name: "java -jar (dev)".into(),
            command: "java".into(),
            args: jar_args.clone(),
            preview: format!("java {}", jar_args.join(" ")),
        });
    }

    ScannedProject {
        name: fallback_name.to_string(),
        cwd: cwd.to_string(),
        project_type: "gradle".into(),
        detected_manager: Some(manager.into()),
        command,
        args,
        stop_command: None,
        expected_port: if is_spring { Some(8080) } else { None },
        available_scripts,
        suggested_java_major: detect_java_major_in_dir(dir),
    }
}

fn scan_java_jar_project(
    dir: &Path,
    cwd: &str,
    fallback_name: &str,
    jars: Vec<String>,
) -> ScannedProject {
    let primary_jar = jars[0].clone();
    let args = vec![
        "-jar".into(),
        primary_jar,
        SPRING_APP_DEV_PROFILE_ARG.into(),
    ];
    let available_scripts: Vec<ScriptOption> = jars
        .into_iter()
        .map(|jar| {
            let jar_args = vec!["-jar".into(), jar.clone(), SPRING_APP_DEV_PROFILE_ARG.into()];
            ScriptOption {
                name: format!("java -jar {} (dev)", jar),
                command: "java".into(),
                args: jar_args.clone(),
                preview: format!("java {}", jar_args.join(" ")),
            }
        })
        .collect();

    let expected_port = if has_spring_config_files(dir) {
        Some(8080)
    } else {
        None
    };

    ScannedProject {
        name: fallback_name.to_string(),
        cwd: cwd.to_string(),
        project_type: "java".into(),
        detected_manager: Some("java".into()),
        command: "java".into(),
        args,
        stop_command: None,
        expected_port,
        available_scripts,
        suggested_java_major: None,
    }
}

fn find_wrapper_upward(dir: &Path, wrapper_name: &str) -> Option<PathBuf> {
    let local = dir.join(wrapper_name);
    if local.is_file() {
        return Some(local);
    }
    if dir.join(".git").exists() {
        return None;
    }
    let mut cur = dir.to_path_buf();
    for _ in 1..=MAX_MONOREPO_UPWARD_DEPTH {
        let Some(parent) = cur.parent() else {
            break;
        };
        let candidate = parent.join(wrapper_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if parent.join(".git").exists() {
            break;
        }
        cur = parent.to_path_buf();
    }
    None
}

fn scan_python_project(dir: &Path, cwd: &str, fallback_name: &str) -> ScannedProject {
    let pyproject = fs::read_to_string(dir.join("pyproject.toml")).unwrap_or_default();
    let reqs = fs::read_to_string(dir.join("requirements.txt")).unwrap_or_default();
    let combined = format!("{}\n{}", pyproject, reqs).to_ascii_lowercase();

    let use_uv = dir.join("uv.lock").is_file() || combined.contains("[tool.uv]");
    let venv_python = find_venv_python(dir);

    let (command, detected_manager, prefix_args): (String, String, Vec<String>) = if use_uv {
        ("uv".into(), "uv".into(), vec!["run".into()])
    } else if let Some(py) = venv_python {
        (py.to_string_lossy().to_string(), "venv".into(), vec![])
    } else {
        #[cfg(windows)]
        {
            ("python".into(), "python".into(), vec![])
        }
        #[cfg(unix)]
        {
            ("python3".into(), "python3".into(), vec![])
        }
    };

    let mut args = prefix_args.clone();
    let mut expected_port = None;

    if dir.join("manage.py").is_file() {
        if use_uv {
            args.push("python".into());
        }
        args.push("manage.py".into());
        args.push("runserver".into());
        expected_port = Some(8000);
    } else if combined.contains("uvicorn") || combined.contains("fastapi") {
        if use_uv {
            args.push("uvicorn".into());
        } else {
            args.push("-m".into());
            args.push("uvicorn".into());
        }
        let target = if dir.join("app.py").is_file() {
            "app:app"
        } else {
            "main:app"
        };
        args.push(target.into());
        args.push("--reload".into());
        expected_port = Some(8000);
    } else if combined.contains("flask") {
        if use_uv {
            args.push("flask".into());
        } else {
            args.push("-m".into());
            args.push("flask".into());
        }
        args.push("run".into());
        expected_port = Some(5000);
    } else if dir.join("main.py").is_file() {
        if use_uv {
            args.push("python".into());
        }
        args.push("main.py".into());
    } else if dir.join("app.py").is_file() {
        if use_uv {
            args.push("python".into());
        }
        args.push("app.py".into());
    } else {
        if use_uv {
            args.push("python".into());
        }
        args.push("main.py".into());
    }

    let available_scripts = vec![ScriptOption {
        name: "default".into(),
        command: command.clone(),
        args: args.clone(),
        preview: format!("{} {}", command, args.join(" ")),
    }];

    ScannedProject {
        name: fallback_name.to_string(),
        cwd: cwd.to_string(),
        project_type: "python".into(),
        detected_manager: Some(detected_manager),
        command,
        args,
        stop_command: None,
        expected_port,
        available_scripts,
        suggested_java_major: None,
    }
}

fn find_venv_python(dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = [
        dir.join(".venv").join("Scripts").join("python.exe"),
        dir.join("venv").join("Scripts").join("python.exe"),
    ];
    #[cfg(unix)]
    let candidates = [
        dir.join(".venv").join("bin").join("python3"),
        dir.join(".venv").join("bin").join("python"),
        dir.join("venv").join("bin").join("python3"),
        dir.join("venv").join("bin").join("python"),
    ];
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
}

fn scan_docker_compose(cwd: &str, fallback_name: &str) -> ScannedProject {
    ScannedProject {
        name: fallback_name.to_string(),
        cwd: cwd.to_string(),
        project_type: "docker".into(),
        detected_manager: Some("docker-compose".into()),
        command: "docker".into(),
        args: vec!["compose".into(), "up".into()],
        stop_command: Some(StopCommand {
            program: "docker".into(),
            args: vec!["compose".into(), "stop".into()],
            timeout_ms: 15_000,
        }),
        expected_port: None,
        available_scripts: vec![ScriptOption {
            name: "docker compose up".into(),
            command: "docker".into(),
            args: vec!["compose".into(), "up".into()],
            preview: "docker compose up".into(),
        }],
        suggested_java_major: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_monorepo_upward_lockfile_search_and_git_boundary() {
        let root = tempfile::tempdir().unwrap();
        // Create repo root with .git and pnpm-lock.yaml
        let repo = root.path().join("monorepo");
        let subpkg = repo.join("packages").join("apps").join("admin-web");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&subpkg).unwrap();
        fs::write(repo.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
        fs::write(
            subpkg.join("package.json"),
            r#"{"name":"admin-web","scripts":{"dev":"vite --port 5175"}}"#,
        )
        .unwrap();

        let scanned = scan_project_dir(&subpkg).unwrap();
        assert_eq!(scanned.name, "admin-web");
        assert_eq!(scanned.detected_manager.as_deref(), Some("pnpm"));
        assert_eq!(scanned.command, "pnpm");
        assert_eq!(scanned.args, vec!["run", "dev"]);
        assert_eq!(scanned.expected_port, Some(5175));

        // Now place a yarn.lock ABOVE .git and verify scanner stops at .git boundary!
        let outer = tempfile::tempdir().unwrap();
        fs::write(outer.path().join("yarn.lock"), "").unwrap();
        let inner_repo = outer.path().join("inner-repo");
        let inner_pkg = inner_repo.join("packages").join("web");
        fs::create_dir_all(inner_repo.join(".git")).unwrap();
        fs::create_dir_all(&inner_pkg).unwrap();
        fs::write(inner_pkg.join("package.json"), r#"{"name":"web"}"#).unwrap();

        let scanned_inner = scan_project_dir(&inner_pkg).unwrap();
        // Must NOT pick up outer yarn.lock above .git!
        assert_eq!(scanned_inner.detected_manager.as_deref(), Some("npm"));
    }

    #[test]
    fn test_monorepo_max_4_levels_cap() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("pnpm-lock.yaml"), "").unwrap();
        // Depth 5 (a/b/c/d/e) exceeds max 4 levels
        let deep = root.path().join("a").join("b").join("c").join("d").join("e");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("package.json"), r#"{"name":"too-deep"}"#).unwrap();

        let scanned = scan_project_dir(&deep).unwrap();
        assert_eq!(scanned.detected_manager.as_deref(), Some("npm"));

        // Depth 4 (a/b/c/d) must succeed
        let ok_depth = root.path().join("a").join("b").join("c").join("d");
        fs::write(ok_depth.join("package.json"), r#"{"name":"ok-depth"}"#).unwrap();
        let scanned_ok = scan_project_dir(&ok_depth).unwrap();
        assert_eq!(scanned_ok.detected_manager.as_deref(), Some("pnpm"));
    }

    #[test]
    fn test_gradle_no_daemon_and_docker_stop_command_and_python_venv() {
        // Gradle
        let gdir = tempfile::tempdir().unwrap();
        fs::write(gdir.path().join("build.gradle.kts"), "plugins { id(\"org.springframework.boot\") }").unwrap();
        fs::write(gdir.path().join(gradle_wrapper_name()), "@echo off\r\n").unwrap();
        let g = scan_project_dir(gdir.path()).unwrap();
        assert_eq!(g.project_type, "gradle");
        assert_eq!(
            g.args,
            vec![
                "bootRun",
                "--no-daemon",
                "--args=--spring.profiles.active=dev"
            ]
        );
        assert_eq!(g.expected_port, Some(8080));

        // Docker Compose
        let ddir = tempfile::tempdir().unwrap();
        fs::write(ddir.path().join("compose.yaml"), "services:\n  db:\n    image: postgres\n").unwrap();
        let d = scan_project_dir(ddir.path()).unwrap();
        assert_eq!(d.project_type, "docker");
        assert_eq!(
            d.stop_command,
            Some(StopCommand {
                program: "docker".into(),
                args: vec!["compose".into(), "stop".into()],
                timeout_ms: 15_000
            })
        );

        // Python venv
        let pdir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let venv_py = pdir.path().join(".venv").join("Scripts").join("python.exe");
        #[cfg(unix)]
        let venv_py = pdir.path().join(".venv").join("bin").join("python3");
        fs::create_dir_all(venv_py.parent().unwrap()).unwrap();
        fs::write(&venv_py, "").unwrap();
        fs::write(pdir.path().join("requirements.txt"), "fastapi\nuvicorn\n").unwrap();
        let p = scan_project_dir(pdir.path()).unwrap();
        assert_eq!(p.project_type, "python");
        assert_eq!(p.detected_manager.as_deref(), Some("venv"));
        assert!(p.command.ends_with(if cfg!(windows) { "python.exe" } else { "python3" }));
        assert_eq!(p.expected_port, Some(8000));
    }

    #[test]
    fn test_java_spring_boot_dev_profile_prefill() {
        // 1. Maven Spring Boot (direct pom.xml reference + built target jar)
        let mdir = tempfile::tempdir().unwrap();
        fs::write(
            mdir.path().join("pom.xml"),
            "<project><dependencies><dependency><artifactId>spring-boot-starter-web</artifactId></dependency></dependencies></project>",
        )
        .unwrap();
        fs::write(mdir.path().join(maven_wrapper_name()), "@echo off\r\n").unwrap();
        fs::create_dir_all(mdir.path().join("target")).unwrap();
        fs::write(mdir.path().join("target").join("order-service-plain.jar"), "").unwrap();
        fs::write(mdir.path().join("target").join("order-service.jar"), "").unwrap();

        let m = scan_project_dir(mdir.path()).unwrap();
        assert_eq!(m.project_type, "maven");
        assert_eq!(m.detected_manager.as_deref(), Some("mvnw"));
        assert_eq!(
            m.args,
            vec!["spring-boot:run", "-Dspring-boot.run.profiles=dev"]
        );
        assert_eq!(m.expected_port, Some(8080));
        assert!(m.available_scripts.iter().any(|s| {
            s.command == "java"
                && s.args
                    == vec![
                        "-jar".to_string(),
                        rel_join("target", "order-service.jar"),
                        "--spring.profiles.active=dev".to_string(),
                    ]
        }));

        // 2. Maven multi-module Spring Boot child (spring-boot declared in parent, detected via application-dev.yml)
        let child_dir = tempfile::tempdir().unwrap();
        fs::write(
            child_dir.path().join("pom.xml"),
            "<project><parent><artifactId>corp-parent</artifactId></parent></project>",
        )
        .unwrap();
        fs::create_dir_all(child_dir.path().join("src").join("main").join("resources")).unwrap();
        fs::write(
            child_dir
                .path()
                .join("src")
                .join("main")
                .join("resources")
                .join("application-dev.yml"),
            "server:\n  port: 8081\n",
        )
        .unwrap();
        let child = scan_project_dir(child_dir.path()).unwrap();
        assert_eq!(
            child.args,
            vec!["spring-boot:run", "-Dspring-boot.run.profiles=dev"]
        );
        assert_eq!(child.expected_port, Some(8080));

        // 3. Plain non-Spring Maven project stays on `exec:java` without forcing profile
        let plain_mvn = tempfile::tempdir().unwrap();
        fs::write(plain_mvn.path().join("pom.xml"), "<project><artifactId>cli-tool</artifactId></project>").unwrap();
        let pm = scan_project_dir(plain_mvn.path()).unwrap();
        assert_eq!(pm.args, vec!["exec:java"]);
        assert_eq!(pm.expected_port, None);
        assert_eq!(
            pm.available_scripts[0].args,
            vec!["spring-boot:run", "-Dspring-boot.run.profiles=dev"]
        );

        // 4. Gradle with build/libs jar option
        let gdir = tempfile::tempdir().unwrap();
        fs::write(
            gdir.path().join("build.gradle"),
            "plugins { id 'org.springframework.boot' version '3.3.0' }",
        )
        .unwrap();
        fs::create_dir_all(gdir.path().join("build").join("libs")).unwrap();
        fs::write(gdir.path().join("build").join("libs").join("api-0.1.0-plain.jar"), "").unwrap();
        fs::write(gdir.path().join("build").join("libs").join("api-0.1.0.jar"), "").unwrap();
        let g = scan_project_dir(gdir.path()).unwrap();
        assert_eq!(
            g.args,
            vec![
                "bootRun",
                "--no-daemon",
                "--args=--spring.profiles.active=dev",
            ]
        );
        assert!(g.available_scripts.iter().any(|s| {
            s.command == "java"
                && s.args
                    == vec![
                        "-jar".to_string(),
                        rel_join(&rel_join("build", "libs"), "api-0.1.0.jar"),
                        "--spring.profiles.active=dev".to_string(),
                    ]
        }));

        // 5. Standalone JAR directory filters out sources/plain jars and places profile arg after jar
        let jdir = tempfile::tempdir().unwrap();
        fs::write(jdir.path().join("svc-sources.jar"), "").unwrap();
        fs::write(jdir.path().join("svc-plain.jar"), "").unwrap();
        fs::write(jdir.path().join("billing.jar"), "").unwrap();
        fs::write(jdir.path().join("gateway.jar"), "").unwrap();
        let j = scan_project_dir(jdir.path()).unwrap();
        assert_eq!(j.project_type, "java");
        assert_eq!(j.detected_manager.as_deref(), Some("java"));
        assert_eq!(j.command, "java");
        assert_eq!(
            j.args,
            vec!["-jar", "billing.jar", "--spring.profiles.active=dev"]
        );
        assert_eq!(j.expected_port, None);
        assert_eq!(j.available_scripts.len(), 2);
        assert_eq!(
            j.available_scripts[1].args,
            vec!["-jar", "gateway.jar", "--spring.profiles.active=dev"]
        );

        // Standalone JAR directory with Spring config infers port 8080
        fs::create_dir_all(jdir.path().join("config")).unwrap();
        fs::write(jdir.path().join("config").join("application.yml"), "").unwrap();
        let j_spring = scan_project_dir(jdir.path()).unwrap();
        assert_eq!(j_spring.expected_port, Some(8080));
    }

    #[test]
    fn test_detect_suggested_java_major_from_pom_and_gradle() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("pom.xml"),
            "<project><properties><java.version>21</java.version></properties></project>",
        )
        .unwrap();
        assert_eq!(detect_java_major_in_dir(dir.path()), Some(21));
        let m = scan_maven_project(dir.path(), "p", "demo");
        assert_eq!(m.suggested_java_major, Some(21));

        fs::remove_file(dir.path().join("pom.xml")).unwrap();
        fs::write(
            dir.path().join("build.gradle.kts"),
            "java { toolchain { languageVersion.set(JavaLanguageVersion.of(17)) } }",
        )
        .unwrap();
        assert_eq!(detect_java_major_in_dir(dir.path()), Some(17));
        let g = scan_gradle_project(dir.path(), "p", "demo");
        assert_eq!(g.suggested_java_major, Some(17));

        let empty = tempfile::tempdir().unwrap();
        assert_eq!(detect_java_major_in_dir(empty.path()), None);
    }
}
