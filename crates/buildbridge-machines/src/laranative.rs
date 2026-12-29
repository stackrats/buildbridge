//! LaraNative apps: what the project says about itself on the host, and the shell that builds
//! it where the build runs.
//!
//! A LaraNative app is a Laravel app, Rust's or Go's, with a Tauri shell in `native/`. Its own
//! `laranative` command keeps that shell: it writes the app's name, identifier and version into
//! it from the app's `.env`, generates `native/gen/android` and `native/gen/apple` the first
//! time each is built, and brings the plugins, icons and permissions up to date before every
//! build. So buildbridge does not repeat any of it. The recipe runs the app's `laranative` up to
//! the point where it would start Tauri's build, and then runs that build itself, because the
//! signing and the Xcode build are buildbridge's.
//!
//! The app compiles its public settings in: `APP_NAME`, its languages, `NATIVE_*`, and `VITE_*`
//! through its frontend. They live in `.env`, which no snapshot carries, so exactly those lines
//! are sent beside the source and nothing else in the file is.

use super::*;
use crate::android::{HOME_CONTAINER_DIR, container_exec_command};
use crate::frameworks::ProjectMarkers;
use crate::recipes::RecipeTools;
use crate::recipes::under;
use ts_rs::TS;

/// Installed on first use where a build runs. The app's own version is used when it is newer.
const LARANATIVE_VERSION: &str = "0.4.0";
const LARANATIVE_LINUX_X64_SHA256: &str =
    "f4d9c9888246bb577cc4866aaec3285b645b3d8c51c1307e5d81595069021bf8";
const LARANATIVE_DARWIN_X64_SHA256: &str =
    "7513a8cd922b3b2f636d7d898ee12df93581dcadae5d01cc56c8d967fde52c22";
const RUSTUP_VERSION: &str = "1.29.4";
const RUSTUP_LINUX_X64_SHA256: &str =
    "dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13";
const RUSTUP_DARWIN_X64_SHA256: &str =
    "f97e49b1b02ec47930267463c8f1167971e1cef8b664ef98eabb891cdd420d40";
const TAURI_CLI_VERSION: &str = "2.13.1";
const TAURI_CLI_LINUX_X64_SHA256: &str =
    "a7ce5f42f83c7c6d943b64497969a36d496ca7a10f5be1c4e231e4c29684a245";
const TAURI_CLI_DARWIN_X64_SHA256: &str =
    "e6e9fbb485e76150007e0977da7739195d1ff001b1eb9d0c59449871db4f9bc7";
const GO_VERSION: &str = "1.27.5";
const GO_LINUX_X64_SHA256: &str =
    "174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91";
const GO_DARWIN_X64_SHA256: &str =
    "830cfc7aa9cac957f03908131bee2a0e0e5d5b22f1596e2b5dcdd8740e1ee597";
const XCODEGEN_VERSION: &str = "2.49.1";
const XCODEGEN_SHA256: &str = "85a9fc411a8d0c1679093b9cd56f6cc4d6b360758eb8a0819cc730e10730f63b";
const NDK_VERSION: &str = "30.0.16248370";
/// For a builder with none yet: LaraNative asks for one before it builds. Gradle installs the one
/// the project compiles against itself.
const ANDROID_SDK_PLATFORM: &str = "platforms;android-36";

/// Where an app that updates itself keeps which code each of its releases was built with.
pub const UPDATES_FILE: &str = "native/updates.json";

const NAME_KEY: &str = "APP_NAME";
/// The language the app speaks, and the one for what that lacks.
const LOCALE_KEYS: [&str; 2] = ["APP_LOCALE", "APP_FALLBACK_LOCALE"];
const PHONE_PREFIX: &str = "NATIVE_";
const VITE_PREFIX: &str = "VITE_";
const ID_KEY: &str = "NATIVE_APP_ID";
const VERSION_KEY: &str = "NATIVE_APP_VERSION";
const VERSION_CODE_KEY: &str = "NATIVE_APP_VERSION_CODE";

/// A processor an Android build carries the app's own code for, by the name Tauri and
/// LaraNative give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum AndroidArchitecture {
    /// Every current phone.
    #[serde(rename = "aarch64")]
    Aarch64,
    /// Older 32-bit phones.
    #[serde(rename = "armv7")]
    Armv7,
    /// Emulators and Chromebooks.
    #[serde(rename = "x86_64")]
    X86_64,
    /// Older 32-bit emulators.
    #[serde(rename = "i686")]
    I686,
}

impl AndroidArchitecture {
    fn tauri_target(self) -> &'static str {
        match self {
            Self::Aarch64 => "aarch64",
            Self::Armv7 => "armv7",
            Self::X86_64 => "x86_64",
            Self::I686 => "i686",
        }
    }

    fn rust_target(self) -> &'static str {
        match self {
            Self::Aarch64 => "aarch64-linux-android",
            Self::Armv7 => "armv7-linux-androideabi",
            Self::X86_64 => "x86_64-linux-android",
            Self::I686 => "i686-linux-android",
        }
    }
}

/// The processors a build is for: the ones asked for, or else phones, as LaraNative's own
/// release is, and emulators too for a debug build.
pub(crate) fn android_architectures(
    requested: &[AndroidArchitecture],
    release: bool,
) -> Vec<AndroidArchitecture> {
    let mut architectures = match (requested, release) {
        ([], true) => vec![AndroidArchitecture::Aarch64],
        ([], false) => vec![AndroidArchitecture::Aarch64, AndroidArchitecture::X86_64],
        (requested, _) => requested.to_vec(),
    };
    architectures.sort();
    architectures.dedup();
    architectures
}

// What the project says about itself, on the host.

/// A Tauri shell that depends on LaraNative's runtime, in a Laravel Rust or Laravel Go app.
pub(crate) fn is_laranative(root: &Path) -> bool {
    root.join("native/tauri.conf.json").is_file()
        && (root.join("Cargo.toml").is_file() || root.join("go.mod").is_file())
        && fs::read_to_string(root.join("native/Cargo.toml")).is_ok_and(|manifest| {
            manifest.lines().any(|line| {
                line.trim() == "[dependencies.laranative-runtime]"
                    || line.split_once('=').is_some_and(|(name, _)| {
                        matches!(
                            name.trim(),
                            "laranative-runtime" | "laranative-runtime.workspace"
                        )
                    })
            })
        })
}

/// The name of the package in a `Cargo.toml`.
fn cargo_package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    manifest.lines().find_map(|line| {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            return None;
        }
        let (key, value) = line.split_once('=')?;
        if !in_package || key.trim() != "name" {
            return None;
        }
        let value = value.trim().strip_prefix('"')?.split('"').next()?;
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// Whether the shell has the feature that leaves its web view out, as LaraNative's own do.
pub(crate) fn offers_native_only(root: &Path) -> bool {
    let mut in_features = false;
    fs::read_to_string(root.join("native/Cargo.toml")).is_ok_and(|manifest| {
        manifest.lines().any(|line| {
            let line = line.trim();
            if line.starts_with('[') {
                in_features = line == "[features]";
                return false;
            }
            in_features
                && line
                    .split_once('=')
                    .is_some_and(|(name, _)| name.trim().trim_matches('"') == "native-only")
        })
    })
}

/// What `laranative` will generate where the build runs: Tauri names the Xcode project after the
/// shell's package, and its Android project always has the one module.
pub(crate) fn predicted_projects(
    markers: &ProjectMarkers<'_>,
    choices: ProjectChoices<'_>,
) -> Result<(Option<IosProject>, Option<AndroidProject>), String> {
    let name = fs::read_to_string(markers.root.join("native/Cargo.toml"))
        .ok()
        .and_then(|manifest| cargo_package_name(&manifest))
        .map(|name| name.replace('_', "-"))
        .filter(|name| crate::project::valid_scheme_name(name))
        .ok_or_else(|| "native/Cargo.toml does not name the app's package.".to_string())?;
    let scheme = format!("{name}_iOS");
    // A committed project's own schemes were checked when it was read.
    if !markers.root.join("native/gen/apple").is_dir()
        && let Some(chosen) = choices.scheme.map(str::trim).filter(|it| !it.is_empty())
        && chosen != scheme
    {
        return Err(format!(
            "LaraNative generates the iOS project with the scheme {scheme}; there is no scheme {chosen} to choose."
        ));
    }
    if !markers.root.join("native/gen/android").is_dir()
        && let Some(chosen) = choices.module.map(str::trim).filter(|it| !it.is_empty())
        && !matches!(chosen, ":app" | "app")
    {
        return Err(format!(
            "LaraNative generates the Android project with one application module, :app; there is no module {chosen} to choose."
        ));
    }
    Ok((
        Some(IosProject {
            container: format!("native/gen/apple/{name}.xcodeproj"),
            container_kind: XcodeContainerKind::Project,
            project: format!("native/gen/apple/{name}.xcodeproj"),
            scheme: scheme.clone(),
            schemes: vec![scheme],
            app_targets: Vec::new(),
            podfile_dir: None,
            podfile_locked: false,
        }),
        Some(AndroidProject {
            root: "native/gen/android".to_string(),
            module_dir: "app".to_string(),
            module_path: ":app".to_string(),
            modules: vec![":app".to_string()],
            script: "native/gen/android/app/build.gradle.kts".to_string(),
            wrapper: true,
        }),
    ))
}

/// Whether a Podfile asks for a pod. Tauri writes one with none beside every Xcode project it
/// generates, naming a macOS target the project does not have, and never installs it.
pub(crate) fn podfile_has_pods(podfile: &str) -> bool {
    podfile
        .lines()
        .any(|line| line.trim_start().starts_with("pod "))
}

struct EnvLine {
    key: String,
    value: String,
    /// Where the assignment is in the file, for writing it back as it was.
    start: usize,
    end: usize,
}

/// A `.env`'s assignments, as Laravel and Vite read them: `KEY=value`, quoted or not, a quoted
/// value over several lines when it is not closed on its own.
fn env_lines(text: &str) -> Vec<EnvLine> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let line_end = text[at..]
            .find('\n')
            .map_or(text.len(), |length| at + length);
        let (start, line) = (at, &text[at..line_end]);
        at = line_end + 1;
        let trimmed = line.trim_start();
        let trimmed = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            continue;
        }
        let value = value.trim_start();
        let mut end = line_end;
        let value = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                let opened = line_end - value.len() + 1;
                match text[opened..].find(quote) {
                    Some(length) => {
                        let closed = opened + length;
                        if closed > line_end {
                            end = text[closed..]
                                .find('\n')
                                .map_or(text.len(), |length| closed + length);
                            at = end + 1;
                        }
                        &text[opened..closed]
                    }
                    None => value[1..].trim_end(),
                }
            }
            _ => value.split(" #").next().unwrap_or_default().trim_end(),
        };
        found.push(EnvLine {
            key: key.to_string(),
            value: value.to_string(),
            start,
            end,
        });
    }
    found
}

/// `value` with its `${NAME}`, `${NAME:-default}` and `$NAME` references filled in from the rest
/// of the file, as Vite does; a name the file does not have is empty.
fn expand_env(value: &str, lines: &[EnvLine], depth: usize) -> String {
    let lookup = |name: &str| {
        lines
            .iter()
            .rev()
            .find(|line| line.key == name)
            .map(|line| line.value.as_str())
    };
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find('$') {
        if rest[..at].ends_with('\\') {
            out.push_str(&rest[..at - 1]);
            out.push('$');
            rest = &rest[at + 1..];
            continue;
        }
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, default, next) = if let Some(inner) = after.strip_prefix('{') {
            let Some(close) = inner.find('}') else {
                out.push('$');
                rest = after;
                continue;
            };
            let (name, default) = match inner[..close].split_once(":-") {
                Some((name, default)) => (name, default),
                None => (&inner[..close], ""),
            };
            (name, default, &inner[close + 1..])
        } else {
            let length = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (&after[..length], "", &after[length..])
        };
        if name.is_empty() {
            out.push('$');
            rest = after;
            continue;
        }
        let found = lookup(name).filter(|found| !found.is_empty());
        if depth < 8 {
            out.push_str(&expand_env(found.unwrap_or(default), lines, depth + 1));
        }
        rest = next;
    }
    out.push_str(rest);
    out
}

/// The lines of the app's `.env` that are built into the app, for the workspace a build runs in:
/// its name, its languages, its `NATIVE_*` settings, and its `VITE_*` values with what they refer
/// to filled in. `None` when it has none. Everything else in the file stays on this host.
fn phone_env(env: &str) -> Option<String> {
    let lines = env_lines(env);
    let mut out = String::new();
    for line in &lines {
        if line.key == NAME_KEY
            || LOCALE_KEYS.contains(&line.key.as_str())
            || line.key.starts_with(PHONE_PREFIX)
        {
            out.push_str(env[line.start..line.end].trim());
        } else if line.key.starts_with(VITE_PREFIX) {
            let value = expand_env(&line.value, &lines, 0).replace('$', "\\$");
            let quote = if value.contains('"') { '\'' } else { '"' };
            out.push_str(&format!("{}={quote}{value}{quote}", line.key));
        } else {
            continue;
        }
        out.push('\n');
    }
    (!out.is_empty()).then(|| {
        format!(
            "# Written by buildbridge: the project's settings that are built into the app.\n{out}"
        )
    })
}

/// [`phone_env`] for an approved LaraNative project; `None` for any other, or without a `.env`.
pub fn laranative_phone_env(root: &Path, layout: &ProjectLayout) -> Option<String> {
    if layout.kind != ProjectKind::LaraNative {
        return None;
    }
    phone_env(&fs::read_to_string(root.join(".env")).ok()?)
}

/// What a LaraNative app is called, its identifier and its version, as its next build has them:
/// from its `.env`, or else what its shell's configuration was last given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaraNativeApp {
    pub name: Option<String>,
    pub identifier: Option<String>,
    pub development_team: Option<String>,
    pub version: Option<String>,
    /// Whether the version is kept in the `.env`.
    version_in_env: bool,
    /// The one build number for both platforms, when the `.env` has it.
    version_code: Option<u64>,
    /// What the shell's configuration has for each platform. Without any of these, Tauri makes
    /// Android's from the version, and iOS's is the version itself.
    android_code: Option<u64>,
    ios_build: Option<String>,
}

impl LaraNativeApp {
    pub fn read(root: &Path) -> Option<Self> {
        let env = fs::read_to_string(root.join(".env")).unwrap_or_default();
        let config = fs::read_to_string(root.join("native/tauri.conf.json")).ok()?;
        Self::from_files(&env, &config)
    }

    pub(crate) fn from_files(env: &str, config: &str) -> Option<Self> {
        let config: serde_json::Value = serde_json::from_str(config).ok()?;
        let lines = env_lines(env);
        let from_env = |key: &str| {
            lines
                .iter()
                .rev()
                .find(|line| line.key == key)
                .map(|line| line.value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let from_config = |pointer: &str| {
            config
                .pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .filter(|value| !value.is_empty())
        };
        let version = from_env(VERSION_KEY);
        Some(Self {
            // The Laravel skeleton's placeholder is not a name.
            name: from_env(NAME_KEY)
                .filter(|name| name != "Laravel")
                .or_else(|| from_config("/productName")),
            identifier: from_env(ID_KEY).or_else(|| from_config("/identifier")),
            development_team: from_config("/bundle/iOS/developmentTeam"),
            version_in_env: version.is_some(),
            version: version.or_else(|| from_config("/version")),
            version_code: from_env(VERSION_CODE_KEY).and_then(|code| code.parse().ok()),
            android_code: config
                .pointer("/bundle/android/versionCode")
                .and_then(serde_json::Value::as_u64),
            ios_build: from_config("/bundle/iOS/bundleVersion"),
        })
    }

    /// The version and build number the next build carries, when the project says them.
    pub fn project_version(&self, android: bool) -> Option<ProjectVersion> {
        let version = self.version.clone()?;
        let build = self.build_for(&version, android)?;
        Some(ProjectVersion { version, build })
            .filter(|version| validate_laranative_version(version, android).is_ok())
    }

    /// The build number that goes with `version` when only the version is asked for: the one the
    /// project sets itself, or else the version's own.
    pub fn build_for(&self, version: &str, android: bool) -> Option<String> {
        let set = self.version_code.map(|code| code.to_string()).or_else(|| {
            if android {
                self.android_code.map(|code| code.to_string())
            } else {
                self.ios_build.clone()
            }
        });
        match set {
            Some(build) => Some(build),
            None if android => derived_code(version).map(|code| code.to_string()),
            None => Some(version.to_string()),
        }
    }

    /// The file the version is kept in, relative to the project.
    pub fn version_file(&self) -> &'static str {
        if self.version_in_env {
            ".env"
        } else {
            "native/tauri.conf.json"
        }
    }

    /// `contents`, the version's file, with `version` in it.
    pub fn with_version(
        &self,
        contents: &str,
        version: &ProjectVersion,
        android: bool,
    ) -> Result<String, String> {
        validate_laranative_version(version, android)?;
        let whole = version.build.parse::<u32>().is_ok();
        if self.version_in_env {
            if self.version_code.is_some() && !whole {
                return Err(format!(
                    "This app sets {VERSION_CODE_KEY}, so its build number is a whole number, such as 13."
                ));
            }
            let own = if android {
                derived_code(&version.version).map(|code| code.to_string())
            } else {
                Some(version.version.clone())
            };
            let code = (whole
                && (self.version_code.is_some() || own.as_deref() != Some(&version.build)))
            .then_some(version.build.as_str());
            return Ok(env_with_version(contents, &version.version, code));
        }
        let contents = if whole {
            set_tauri_android_project_version(contents, version)?
        } else {
            contents.to_string()
        };
        let mut config: serde_json::Value = serde_json::from_str(&contents)
            .map_err(|error| format!("tauri.conf.json is invalid: {error}"))?;
        let ios = config
            .as_object_mut()
            .map(|config| {
                config.insert("version".to_string(), serde_json::json!(version.version));
                config
                    .entry("bundle")
                    .or_insert_with(|| serde_json::json!({}))
            })
            .and_then(serde_json::Value::as_object_mut)
            .map(|bundle| bundle.entry("iOS").or_insert_with(|| serde_json::json!({})))
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(|| {
                "tauri.conf.json must describe bundle settings as an object.".to_string()
            })?;
        ios.insert(
            "bundleVersion".to_string(),
            serde_json::json!(version.build),
        );
        serde_json::to_string_pretty(&config)
            .map(|text| format!("{text}\n"))
            .map_err(|error| error.to_string())
    }
}

/// Tauri's build number for a version: 1.2.3 is 1002003.
fn derived_code(version: &str) -> Option<u64> {
    let parts = version
        .split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let [major, minor, patch] = parts[..] else {
        return None;
    };
    major
        .checked_mul(1_000_000)?
        .checked_add(minor.checked_mul(1_000)?)?
        .checked_add(patch)
}

/// LaraNative gives both stores one version, so it takes only what both do. An iOS build number
/// may also be the version itself, which is what an app that sets none has.
pub fn validate_laranative_version(version: &ProjectVersion, android: bool) -> Result<(), String> {
    let parts: Vec<&str> = version.version.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err("A LaraNative app's version is three numbers, such as 1.2.0.".to_string());
    }
    if !android && version.build == version.version {
        return Ok(());
    }
    validate_android_version(version)
}

/// An `.env` with the app's version, and its build number where it sets one, on the lines that
/// hold them.
fn env_with_version(env: &str, version: &str, code: Option<&str>) -> String {
    let lines = env_lines(env);
    let has_code = lines.iter().any(|line| line.key == VERSION_CODE_KEY);
    let last_version = lines.iter().rposition(|line| line.key == VERSION_KEY);
    let mut out = String::new();
    let mut at = 0;
    for (index, line) in lines.iter().enumerate() {
        let value = match line.key.as_str() {
            VERSION_KEY => Some(version),
            VERSION_CODE_KEY => code,
            _ => None,
        };
        let Some(value) = value else { continue };
        out.push_str(&env[at..line.start]);
        out.push_str(&format!("{}={value}", line.key));
        if Some(index) == last_version
            && !has_code
            && let Some(code) = code
        {
            out.push_str(&format!("\n{VERSION_CODE_KEY}={code}"));
        }
        at = line.end;
    }
    out.push_str(&env[at..]);
    out
}

/// The app's `native/updates.json` after a release: LaraNative writes down there which code each
/// release was built with, so `laranative updates publish` knows which phones an update suits.
/// The builder's copy has the new release; `host` is the project's own. `None` when there is
/// nothing to add.
pub fn record_laranative_release(
    host: &str,
    built: &str,
    version: &ProjectVersion,
    android: bool,
) -> Option<String> {
    let platform = if android { "android" } else { "ios" };
    // LaraNative's number for a release, on both platforms, is a whole one.
    let build = &match version.build.parse::<u64>() {
        Ok(build) => build.to_string(),
        Err(_) => derived_code(&version.version)?.to_string(),
    };
    let recorded: serde_json::Value = serde_json::from_str(host).ok()?;
    let mut updated = recorded.clone();
    let built_config: serde_json::Value = serde_json::from_str(built).ok()?;
    let release = built_config.get("builds")?.get(build)?;
    release.get(platform)?;
    let builds = updated
        .as_object_mut()?
        .entry("builds")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()?;
    match builds.get_mut(build).and_then(|kept| kept.as_object_mut()) {
        Some(kept) => {
            // What LaraNative leaves out is off, so only the other platform's code is kept.
            kept.retain(|key, _| key != platform && matches!(key.as_str(), "android" | "ios"));
            for (key, value) in release.as_object()? {
                if key == platform || !matches!(key.as_str(), "android" | "ios") {
                    kept.insert(key.clone(), value.clone());
                }
            }
        }
        None => {
            builds.insert(build.to_string(), release.clone());
        }
    }
    if updated == recorded {
        return None;
    }
    let mut text = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut text, formatter);
    AsLaraNativeWrites(&updated)
        .serialize(&mut serializer)
        .ok()?;
    text.push(b'\n');
    String::from_utf8(text).ok()
}

/// The record in the order LaraNative writes it, so that a release adds its own lines to the file
/// and moves no others. The file is kept in Git.
struct AsLaraNativeWrites<'a>(&'a serde_json::Value);

impl Serialize for AsLaraNativeWrites<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        const ORDER: [&str; 8] = [
            "url",
            "key",
            "builds",
            "version",
            "native_only",
            "translations",
            "android",
            "ios",
        ];
        let Some(object) = self.0.as_object() else {
            return self.0.serialize(serializer);
        };
        let mut entries: Vec<_> = object.iter().collect();
        entries.sort_by_key(|(key, _)| {
            let place = ORDER.iter().position(|known| known == key);
            (
                place.unwrap_or(ORDER.len()),
                key.parse::<u64>().unwrap_or(u64::MAX),
                key.as_str(),
            )
        });
        serializer.collect_map(
            entries
                .into_iter()
                .map(|(key, value)| (key, AsLaraNativeWrites(value))),
        )
    }
}

/// The `native/updates.json` in the Android builder's copy of the project, after a release.
pub fn android_laranative_updates(container_name: &str) -> Option<String> {
    let script = format!(
        "/bin/cat {}",
        under(
            &format!("{HOME_CONTAINER_DIR}/BuildBridge/workspaces/active"),
            UPDATES_FILE
        )
    );
    updates_file(container_exec_command(container_name, &script, &[]))
}

/// The same in a macOS guest's, after an archive.
pub fn apple_laranative_updates(
    ssh_port: u16,
    username: &str,
    identity_path: &Path,
    known_hosts_path: &Path,
) -> Option<String> {
    let mut command = guest_ssh_command(ssh_port, username, identity_path, known_hosts_path);
    command.arg(format!(
        "/bin/cat {}",
        under(
            &format!("/Users/{username}/BuildBridge/workspaces/active"),
            UPDATES_FILE
        )
    ));
    updates_file(command)
}

fn updates_file(mut command: Command) -> Option<String> {
    let output = command.stdin(Stdio::null()).tracked_output().ok()?;
    if !output.status.success() || output.stdout.len() > 4 * 1024 * 1024 {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

// The shell that builds it.

/// Where the tools installed for LaraNative are linked, ahead of any others.
fn tools_path(tools: &str) -> String {
    format!(r#"export PATH="{tools}/laranative/bin:$HOME/.cargo/bin:$PATH""#)
}

/// The same, for a guest command that runs after the tools were prepared.
pub(crate) fn guest_tools_path() -> String {
    format!("{}; ", tools_path("$HOME/.buildbridge/tools"))
}

/// Installs whatever of LaraNative's toolchain is missing: Rust, the Tauri command line, Go for
/// a Laravel Go app, the `laranative` command, and what each platform's build needs. Every
/// download is pinned by SHA-256 except a `laranative` newer than this buildbridge knows, which
/// is checked against the digest published beside it.
pub(crate) fn tools_preparation(
    layout: &ProjectLayout,
    workspace: &str,
    tools: &RecipeTools,
    architectures: &[AndroidArchitecture],
) -> String {
    if layout.kind != ProjectKind::LaraNative {
        return String::new();
    }
    let root = shell_single_quote(workspace);
    let native = under(workspace, "native");
    let dir = format!("{}/laranative", tools.tools);
    let path = tools_path(&tools.tools);
    let version_check = tauri_version_check();
    let pick = |linux: &'static str, macos: &'static str| if tools.macos { macos } else { linux };
    let rust_triple = pick("x86_64-unknown-linux-gnu", "x86_64-apple-darwin");
    let rust_targets = if tools.macos {
        "aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios".to_string()
    } else {
        architectures
            .iter()
            .map(|architecture| architecture.rust_target())
            .collect::<Vec<_>>()
            .join(" ")
    };
    // What the image or macOS does not bring for either platform.
    let platform = if tools.macos {
        let archive = format!("{dir}/xcodegen.zip");
        let home = format!("{dir}/xcodegen-{XCODEGEN_VERSION}");
        let check = tools.sha256_check(XCODEGEN_SHA256, &archive);
        format!(
            r#"if ! command -v xcodegen >/dev/null 2>&1; then
    /bin/rm -rf "{home}"
    /usr/bin/curl --fail --location --show-error --silent "https://github.com/yonaskolb/XcodeGen/releases/download/{XCODEGEN_VERSION}/xcodegen.zip" --output "{archive}"
    {check}
    /usr/bin/ditto -x -k "{archive}" "{home}"
    /bin/rm -f "{archive}"
    /usr/bin/printf '#!/bin/sh\nexec "%s" "$@"\n' "{home}/xcodegen/bin/xcodegen" > "{dir}/bin/xcodegen"
    /bin/chmod 755 "{home}/xcodegen/bin/xcodegen" "{dir}/bin/xcodegen"
fi
"#
        )
    } else {
        format!(
            r#"if ! command -v cc >/dev/null 2>&1 || ! command -v git >/dev/null 2>&1 || ! command -v unzip >/dev/null 2>&1 || ! command -v pkg-config >/dev/null 2>&1; then
    export DEBIAN_FRONTEND=noninteractive
    /usr/bin/apt-get update -qq
    /usr/bin/apt-get install -qq -y --no-install-recommends gcc libc6-dev git unzip pkg-config > /dev/null
fi
# LaraNative looks for one before it builds.
if /bin/test -z "$(/usr/bin/find "$ANDROID_HOME/platforms" -maxdepth 2 -path '*/android-[0-9]*/android.jar' 2>/dev/null)"; then
    "$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" --sdk_root="$ANDROID_HOME" "{ANDROID_SDK_PLATFORM}" > /dev/null
fi
if /bin/test -z "${{NDK_HOME:-}}"; then
    if /bin/test -z "$(/usr/bin/find "$ANDROID_HOME/ndk" -mindepth 2 -maxdepth 2 -name source.properties 2>/dev/null)"; then
        "$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" --sdk_root="$ANDROID_HOME" "ndk;{NDK_VERSION}" > /dev/null
    fi
    for ndk in "$ANDROID_HOME"/ndk/*; do
        if /bin/test -f "$ndk/source.properties"; then
            export NDK_HOME="$ndk"
        fi
    done
fi
if /bin/test -z "${{NDK_HOME:-}}"; then
    /usr/bin/printf '%s\n' 'The Android NDK could not be installed on this builder.' >&2
    exit 1
fi
"#
        )
    };
    let rustup_check = tools.sha256_check(
        pick(RUSTUP_LINUX_X64_SHA256, RUSTUP_DARWIN_X64_SHA256),
        &format!("{dir}/rustup-init"),
    );
    let tauri_archive = format!("{dir}/{}", pick("cargo-tauri.tgz", "cargo-tauri.zip"));
    let tauri_asset = pick(
        "cargo-tauri-x86_64-unknown-linux-gnu.tgz",
        "cargo-tauri-x86_64-apple-darwin.zip",
    );
    let tauri_check = tools.sha256_check(
        pick(TAURI_CLI_LINUX_X64_SHA256, TAURI_CLI_DARWIN_X64_SHA256),
        &tauri_archive,
    );
    let tauri_home = format!("{dir}/cargo-tauri-{TAURI_CLI_VERSION}");
    let tauri_unpack = if tools.macos {
        format!(r#"/usr/bin/ditto -x -k "{tauri_archive}" "{tauri_home}""#)
    } else {
        format!(
            r#"/bin/mkdir -p "{tauri_home}"
    /usr/bin/tar -xzf "{tauri_archive}" -C "{tauri_home}""#
        )
    };
    let go_archive = format!("{dir}/go.tar.gz");
    let go_home = format!("{dir}/go-{GO_VERSION}");
    let go_platform = pick("linux-amd64", "darwin-amd64");
    let go_check = tools.sha256_check(pick(GO_LINUX_X64_SHA256, GO_DARWIN_X64_SHA256), &go_archive);
    let laranative_sha256 = pick(LARANATIVE_LINUX_X64_SHA256, LARANATIVE_DARWIN_X64_SHA256);
    let laranative_digest = tools.file_sha256(r#""$laranative_archive""#);
    format!(
        r#"/bin/mkdir -p "{dir}/bin"
{path}
{platform}if ! command -v rustup >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1; then
    /usr/bin/printf '%s\n' 'Installing Rust'
    /usr/bin/curl --fail --location --show-error --silent "https://static.rust-lang.org/rustup/archive/{RUSTUP_VERSION}/{rust_triple}/rustup-init" --output "{dir}/rustup-init"
    {rustup_check}
    /bin/chmod 755 "{dir}/rustup-init"
    "{dir}/rustup-init" -y --no-modify-path --profile minimal --default-toolchain stable
    /bin/rm -f "{dir}/rustup-init"
    /usr/bin/touch "{dir}/rust-updated"
fi
# Laravel follows Rust's stable releases closely. An app that pins its own is not affected.
if /bin/test -z "$(/usr/bin/find "{dir}/rust-updated" -mtime -14 2>/dev/null)"; then
    if rustup update stable --no-self-update; then
        /usr/bin/touch "{dir}/rust-updated"
    else
        /usr/bin/printf '%s\n' 'Rust could not be updated; building with the version installed.'
    fi
fi
(cd {native} && rustc --version && rustup target add {rust_targets})
{version_check}
if ! tauri_supported; then
    /usr/bin/printf '%s\n' 'Installing the Tauri command line {TAURI_CLI_VERSION}'
    /bin/rm -rf "{tauri_home}"
    /usr/bin/curl --fail --location --show-error --silent "https://github.com/tauri-apps/tauri/releases/download/tauri-cli-v{TAURI_CLI_VERSION}/{tauri_asset}" --output "{tauri_archive}"
    {tauri_check}
    {tauri_unpack}
    /bin/rm -f "{tauri_archive}"
    /bin/chmod 755 "{tauri_home}/cargo-tauri"
    /bin/ln -sfn "{tauri_home}/cargo-tauri" "{dir}/bin/cargo-tauri"
    tauri_supported
fi
if /bin/test -f {root}/go.mod && ! command -v go >/dev/null 2>&1; then
    /usr/bin/printf '%s\n' 'Installing Go {GO_VERSION}'
    /bin/rm -rf "{go_home}"
    /usr/bin/curl --fail --location --show-error --silent "https://go.dev/dl/go{GO_VERSION}.{go_platform}.tar.gz" --output "{go_archive}"
    {go_check}
    /bin/mkdir -p "{go_home}"
    /usr/bin/tar -xzf "{go_archive}" -C "{go_home}"
    /bin/rm -f "{go_archive}"
    /bin/ln -sfn "{go_home}/go/bin/go" "{dir}/bin/go"
fi
# The app's own version of LaraNative when it is newer than {LARANATIVE_VERSION}: what it has locked, or
# else what it asks for.
laranative_version={LARANATIVE_VERSION}
laranative_locked=$(/usr/bin/sed -n '/^name = "laranative-runtime"$/{{n;s/^version = "\(.*\)"$/\1/p;}}' {root}/Cargo.lock 2>/dev/null | /usr/bin/head -n 1 || true)
laranative_wanted=$(/usr/bin/sed -n 's/^laranative-runtime[ ]*=[^"]*"[=^~ ]*\([0-9][0-9.]*\)".*/\1/p' {native}/Cargo.toml 2>/dev/null | /usr/bin/head -n 1 || true)
for laranative_candidate in "$laranative_locked" "$laranative_wanted"; do
    case "$laranative_candidate" in
        '' | *[!0-9.]*) continue ;;
        *.*.*) ;;
        *.*) laranative_candidate="$laranative_candidate.0" ;;
        *) laranative_candidate="$laranative_candidate.0.0" ;;
    esac
    laranative_version=$(/usr/bin/printf '%s\n%s\n' "$laranative_version" "$laranative_candidate" | /usr/bin/sort -t . -k 1,1n -k 2,2n -k 3,3n | /usr/bin/tail -n 1)
done
install_laranative() {{
    laranative_home="{dir}/laranative-$1"
    laranative_archive="{dir}/laranative-$1.tar.gz"
    laranative_url="https://github.com/stackrats/laranative/releases/download/v$1/laranative-{rust_triple}.tar.gz"
    laranative_sha256="$2"
    if /bin/test ! -x "$laranative_home/laranative"; then
        /usr/bin/printf 'Installing LaraNative %s\n' "$1"
        /bin/rm -rf "$laranative_home" "$laranative_archive"
        /usr/bin/curl --fail --location --show-error --silent "$laranative_url" --output "$laranative_archive" || return 1
        if /bin/test -z "$laranative_sha256"; then
            laranative_sha256=$(/usr/bin/curl --fail --location --show-error --silent "$laranative_url.sha256" | /usr/bin/cut -d ' ' -f 1) || return 1
        fi
        /bin/test "$({laranative_digest})" = "$laranative_sha256" || return 1
        /bin/mkdir -p "$laranative_home" || return 1
        /usr/bin/tar -xzf "$laranative_archive" -C "$laranative_home" --strip-components=1 || return 1
        /bin/rm -f "$laranative_archive"
    fi
    /bin/ln -sfn "$laranative_home/laranative" "{dir}/bin/laranative"
}}
if /bin/test "$laranative_version" = {LARANATIVE_VERSION}; then
    install_laranative {LARANATIVE_VERSION} {laranative_sha256}
elif ! install_laranative "$laranative_version" ''; then
    /usr/bin/printf 'LaraNative %s could not be installed; using %s.\n' "$laranative_version" {LARANATIVE_VERSION}
    install_laranative {LARANATIVE_VERSION} {laranative_sha256}
fi
"#
    )
}

fn tauri_version_check() -> &'static str {
    r#"tauri_supported() {
    cargo-tauri tauri --version 2>/dev/null </dev/null | /usr/bin/awk -F '[ .]' '$1 == "tauri-cli" && $2 == 2 && $3 >= 13 { supported = 1 } END { exit !supported }'
}"#
}

/// Stands in for `cargo` while `laranative` prepares the app. Everything goes on to the real one
/// but Tauri's build, which buildbridge runs itself afterwards: `laranative` is left a file where
/// it looks for what was built, so that it finishes, and writes down the release for updates.
/// The pause keeps the file's time later than the start `laranative` noted.
const CARGO_STAND_IN: &str = r#"#!/bin/sh
if [ "${APPLE_DEVELOPMENT_TEAM:-}" = BUILDBRIDGE ]; then unset APPLE_DEVELOPMENT_TEAM; fi
case "$1 $2 $3" in
    "tauri android build") made=gen/android/app/build/outputs/buildbridge ;;
    "tauri ios build") made=gen/apple/build/buildbridge ;;
    *) exec "$BUILDBRIDGE_CARGO" "$@" ;;
esac
/bin/sleep 1
/bin/mkdir -p "$made" && : > "$made/unbuilt.apk" && : > "$made/unbuilt.ipa""#;

/// Gets the app's native project ready to build with the app's own `laranative`: generated if it
/// is not there, with the app's settings, plugins, permissions, icons and launch screen as they
/// are now. A Tauri shell that is not a Laravel app's, such as LaraNative's own, is generated by
/// Tauri alone when it is missing and otherwise built as it is.
///
/// The commands read nothing from standard input: the signed archive's carries a secret for the
/// step after this one.
fn prepare(
    layout: &ProjectLayout,
    workspace: &str,
    architectures: &[AndroidArchitecture],
    version: Option<&ProjectVersion>,
    macos: bool,
) -> String {
    let root = shell_single_quote(workspace);
    let (platform, project, made) = if macos {
        ("ios", "native/gen/apple", "native/gen/apple/build")
    } else {
        (
            "android",
            "native/gen/android",
            "native/gen/android/app/build/outputs",
        )
    };
    let native = under(workspace, "native");
    let project = under(workspace, project);
    let made = under(workspace, &format!("{made}/buildbridge"));
    let targets = if macos {
        String::new()
    } else {
        target_args(architectures)
    };
    let native_only = native_only_arg(layout, "--native-only");
    let version = version
        .map(|version| {
            let mut exports = format!(
                "export {VERSION_KEY}={}\n",
                shell_single_quote(&version.version)
            );
            if version.build.parse::<u32>().is_ok() {
                exports.push_str(&format!(
                    "export {VERSION_CODE_KEY}={}\n",
                    shell_single_quote(&version.build)
                ));
            }
            exports
        })
        .unwrap_or_default();
    let stand_in = shell_single_quote(CARGO_STAND_IN);
    // Tauri asks for these before it generates an Xcode project, and uses none of them for one
    // without pods.
    let unused_tools = r#"laranative_run=$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/buildbridge-laranative.XXXXXX") || exit 1
    /bin/mkdir "$laranative_run/first" "$laranative_run/last"
    for laranative_unused in idevicesyslog pod gem brew; do
        /usr/bin/printf '#!/bin/sh\nexit 0\n' > "$laranative_run/last/$laranative_unused"
    done
    /bin/chmod 755 "$laranative_run"/last/*"#;
    format!(
        r#"{version}{{
if /usr/bin/awk '/^\[/ {{ app = /^\[dependencies\]/ }} app && /^laravel-rust[ .=]/ || /^\[dependencies\.laravel-rust\]/ {{ found = 1 }} END {{ exit !found }}' {root}/Cargo.toml 2>/dev/null || /usr/bin/grep -Eq '^(require )?[[:space:]]*go\.laravel\.com ' {root}/go.mod 2>/dev/null; then
    if ! command -v laranative >/dev/null 2>&1; then
        /usr/bin/printf '%s\n' 'Install LaraNative here to build this app: cargo install laranative-cli --locked' >&2
        exit 1
    fi
    {unused_tools}
    /usr/bin/printf '%s\n' {stand_in} > "$laranative_run/first/cargo"
    # The frontend is built already, with the project's own package manager.
    /bin/cp "$laranative_run/last/pod" "$laranative_run/first/npm"
    /bin/chmod 755 "$laranative_run/first/cargo"
    laranative_result=0
    (
        BUILDBRIDGE_CARGO=$(command -v cargo) || exit 1
        export BUILDBRIDGE_CARGO
        export APPLE_DEVELOPMENT_TEAM="${{APPLE_DEVELOPMENT_TEAM:-BUILDBRIDGE}}"
        export PATH="$laranative_run/first:$PATH:$laranative_run/last"
        cd {root} && laranative build {platform}{targets}{native_only}
    ) > "$laranative_run/output" 2>&1 || laranative_result=$?
    if /bin/test "$laranative_result" -ne 0; then
        /bin/cat "$laranative_run/output" >&2
        /bin/rm -rf "$laranative_run" {made}
        exit "$laranative_result"
    fi
    # What it changed, and its warnings.
    /usr/bin/grep -E '^  [+~!] ' "$laranative_run/output" || true
    /bin/rm -rf "$laranative_run" {made}
elif /bin/test ! -d {project}; then
    {unused_tools}
    laranative_result=0
    (export PATH="$PATH:$laranative_run/last"; cd {native} && cargo-tauri tauri {platform} init --ci) || laranative_result=$?
    /bin/rm -rf "$laranative_run"
    /bin/test "$laranative_result" -eq 0 || exit "$laranative_result"
fi
}} </dev/null
"#
    )
}

fn target_args(architectures: &[AndroidArchitecture]) -> String {
    architectures
        .iter()
        .map(|architecture| format!(" --target {}", architecture.tauri_target()))
        .collect()
}

fn native_only_arg(layout: &ProjectLayout, argument: &str) -> String {
    if layout.native_only {
        format!(" {argument}")
    } else {
        String::new()
    }
}

/// The step before Gradle or Xcode.
pub(crate) fn sync_script(
    layout: &ProjectLayout,
    workspace: &str,
    tools: &RecipeTools,
    architectures: &[AndroidArchitecture],
    version: Option<&ProjectVersion>,
) -> String {
    let phase = if tools.macos {
        "syncing_ios"
    } else {
        "syncing_android"
    };
    format!(
        "phase {phase}\n{}",
        prepare(layout, workspace, architectures, version, tools.macos)
    )
}

/// Phones download every byte, and an unstripped Laravel app's symbols are over a third of it.
/// Only for the build at hand, as LaraNative's own release does it.
const STRIP_RELEASE: &str = "export CARGO_PROFILE_RELEASE_STRIP=symbols\n";

/// The step before Xcode on the owner's own Mac, with the tools installed there.
pub(crate) fn native_prepare(layout: &ProjectLayout, project: &Path) -> String {
    format!(
        "set -eu\n{}",
        prepare(layout, &project.to_string_lossy(), &[], None, true)
    )
}

/// Runs its arguments, an `xcodebuild`, inside Tauri's session on the owner's own Mac.
pub(crate) fn native_session(layout: &ProjectLayout, project: &Path, debug: bool) -> String {
    format!(
        "set -u\n{}\"$@\"\n",
        ios_session(layout, &project.to_string_lossy(), debug, None, true)
    )
}

/// Tauri compiles the Rust for a simulator for the processor of the Mac it runs on alone, which in
/// a macOS guest is Intel's, so Xcode must not look for the other's.
pub(crate) fn simulator_architectures(
    layout: &ProjectLayout,
    target: UnsignedBuildTarget,
) -> &'static str {
    if layout.kind == ProjectKind::LaraNative && target == UnsignedBuildTarget::Simulator {
        " ARCHS=x86_64"
    } else {
        ""
    }
}

/// Tauri writes its Gradle inputs and compiles the Rust for each processor before bundling.
pub(crate) fn android_build(
    layout: &ProjectLayout,
    workspace: &str,
    debug: bool,
    aab: bool,
    architectures: &[AndroidArchitecture],
) -> String {
    let native = under(workspace, "native");
    let strip = if debug { "" } else { STRIP_RELEASE };
    let debug = if debug { " --debug" } else { "" };
    let aab = if aab { " --aab" } else { "" };
    let targets = target_args(architectures);
    let native_only = native_only_arg(layout, "--features native-only");
    format!(
        "{strip}(cd {native} && cargo-tauri tauri android build --ci --apk{aab}{debug}{targets}{native_only})"
    )
}

/// Keeps Tauri's session alive while buildbridge runs the Xcode build or the signed archive: the
/// project's build phase asks it how to compile the Rust. Unless the app was `prepared` just
/// before, it is prepared again first, since an archive may have a version or an environment that
/// the test build did not.
pub(crate) fn ios_session(
    layout: &ProjectLayout,
    workspace: &str,
    debug: bool,
    version: Option<&ProjectVersion>,
    prepared: bool,
) -> String {
    if layout.kind != ProjectKind::LaraNative {
        return String::new();
    }
    let strip = if debug { "" } else { STRIP_RELEASE };
    let debug = if debug { " --debug" } else { "" };
    let config = version
        .map(|version| {
            let patch = serde_json::json!({
                "version": version.version,
                "bundle": { "iOS": { "bundleVersion": version.build } },
            });
            format!(" --config {}", shell_single_quote(&patch.to_string()))
        })
        .unwrap_or_default();
    let native_only = native_only_arg(layout, "--features native-only");
    let native = under(workspace, "native");
    let options = under(workspace, "native/gen/apple/.tauri/cli-options-server.json");
    let tauri_config = under(workspace, "native/tauri.conf.json");
    let scheme = layout.ios.as_ref().map_or("", |ios| ios.scheme.as_str());
    let info_plist = under(workspace, &format!("native/gen/apple/{scheme}/Info.plist"));
    let build = shell_single_quote(version.map_or("", |version| version.build.as_str()));
    let version_check = tauri_version_check();
    let prepare = if prepared {
        String::new()
    } else {
        prepare(layout, workspace, &[], version, true)
    };
    format!(
        r#"export DEVELOPER_DIR="${{DEVELOPER_DIR:-$HOME/Applications/Xcode.app/Contents/Developer}}"
{version_check}
if ! tauri_supported; then
    /usr/bin/printf '%s\n' 'Install cargo-tauri 2.13 or a newer 2.x release on this builder to start a LaraNative build.' >&2
    exit 1
fi
{prepare}{strip}/bin/rm -f {options}
(cd {native} && exec cargo-tauri tauri ios build --open --ci --no-sign{debug}{native_only}{config}) </dev/null &
tauri_pid=$!
trap '/bin/kill "$tauri_pid" 2>/dev/null || true; wait "$tauri_pid" 2>/dev/null || true' EXIT
tauri_attempt=0
until /bin/test -s {options}; do
    if ! /bin/kill -0 "$tauri_pid" 2>/dev/null || /bin/test "$tauri_attempt" -ge 900; then
        /usr/bin/printf '%s\n' 'The Tauri CLI could not start the mobile build session.' >&2
        exit 1
    fi
    tauri_attempt=$((tauri_attempt + 1))
    /bin/sleep 1
done
# Tauri has written the version into the app by now. The build number it writes only after an
# archive of its own, so without this the app keeps the one its project was generated with.
if /bin/test -f {info_plist}; then
    ios_build={build}
    if /bin/test -z "$ios_build"; then
        ios_build=$(/usr/bin/plutil -extract bundle.iOS.bundleVersion raw -o - {tauri_config} 2>/dev/null) ||
            ios_build=$(/usr/bin/plutil -extract CFBundleShortVersionString raw -o - {info_plist}) || exit 1
    fi
    /usr/bin/plutil -replace CFBundleVersion -string "$ios_build" {info_plist} || exit 1
fi
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: &str = r#"APP_NAME="Trail Builds"
APP_KEY=base64:server-secret
APP_LOCALE=es
APP_FALLBACK_LOCALE=en
APP_FAKER_LOCALE=es_ES
DB_PASSWORD='hunter
APP_NAME=not-this-one'
NATIVE_APP_ID=com.example.trail
export NATIVE_SERVER_URL=https://trail.example.com # the phone's server
REVERB_APP_KEY=public-key
REVERB_APP_SECRET=server-secret
REVERB_PORT=
VITE_REVERB_APP_KEY="${REVERB_APP_KEY}"
VITE_REVERB_URL=wss://$REVERB_APP_KEY.example.com:${REVERB_PORT:-443}
VITE_MISSING=${NOT_THERE}
VITE_PRICE='it is \$5'
MAIL_FROM_NAME="${APP_NAME}"
"#;

    fn layout(native_only: bool) -> ProjectLayout {
        let mut layout = ProjectLayout {
            kind: ProjectKind::LaraNative,
            native_only,
            ..ProjectLayout::capacitor_default()
        };
        let ios = layout.ios.as_mut().unwrap();
        ios.project = "native/gen/apple/trail-native.xcodeproj".to_string();
        ios.container = ios.project.clone();
        ios.container_kind = XcodeContainerKind::Project;
        ios.podfile_dir = None;
        layout.android.as_mut().unwrap().root = "native/gen/android".to_string();
        layout
    }

    fn tools(macos: bool) -> RecipeTools {
        RecipeTools {
            tools: "/home/b/.buildbridge/tools".to_string(),
            node_root: "/home/b/.buildbridge/tools/node".to_string(),
            pnpm: "/home/b/.buildbridge/tools/pnpm".to_string(),
            pod: None,
            macos,
        }
    }

    fn version(version: &str, build: &str) -> ProjectVersion {
        ProjectVersion {
            version: version.to_string(),
            build: build.to_string(),
        }
    }

    /// Fails when a shell the build runs under cannot read the script.
    fn assert_parses(script: &str) {
        for shell in ["/bin/sh", "/bin/bash", "/bin/zsh"] {
            if !Path::new(shell).is_file() {
                continue;
            }
            let output = Command::new(shell)
                .args(["-n", "-c", script])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{shell}: {}\n{script}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn only_the_settings_built_into_the_app_leave_the_env() {
        let sent = phone_env(ENV).unwrap();
        assert_eq!(
            sent,
            r#"# Written by buildbridge: the project's settings that are built into the app.
APP_NAME="Trail Builds"
APP_LOCALE=es
APP_FALLBACK_LOCALE=en
NATIVE_APP_ID=com.example.trail
export NATIVE_SERVER_URL=https://trail.example.com # the phone's server
VITE_REVERB_APP_KEY="public-key"
VITE_REVERB_URL="wss://public-key.example.com:443"
VITE_MISSING=""
VITE_PRICE="it is \$5"
"#
        );
        assert!(!sent.contains("server-secret") && !sent.contains("hunter"));
        assert_eq!(
            phone_env(&sent).unwrap(),
            sent,
            "a second pass changes nothing"
        );
        assert_eq!(phone_env("APP_KEY=base64:server-secret\n"), None);
    }

    #[test]
    fn settings_that_refer_to_themselves_end() {
        let sent = phone_env("VITE_A=${VITE_B}\nVITE_B=${VITE_A}x\n").unwrap();
        assert!(sent.contains("VITE_A="), "{sent}");
    }

    #[test]
    fn no_other_kind_of_project_sends_any_of_its_env() {
        let root = crate::test_scripts::fixture_dir("laranative-env");
        fs::write(root.join(".env"), ENV).unwrap();
        assert!(laranative_phone_env(&root, &layout(false)).is_some());
        assert_eq!(
            laranative_phone_env(&root, &ProjectLayout::capacitor_default()),
            None
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_app_is_named_by_its_env_before_its_shell() {
        let config = r#"{"productName":"trail","identifier":"com.example.old","version":"0.9.0","bundle":{"iOS":{"developmentTeam":"ABCDE12345"}}}"#;
        let app = LaraNativeApp::from_files(ENV, config).unwrap();
        assert_eq!(app.name.as_deref(), Some("Trail Builds"));
        assert_eq!(app.identifier.as_deref(), Some("com.example.trail"));
        assert_eq!(app.development_team.as_deref(), Some("ABCDE12345"));
        assert_eq!(app.version.as_deref(), Some("0.9.0"));
        let app = LaraNativeApp::from_files("APP_NAME=Laravel\n", config).unwrap();
        assert_eq!(app.name.as_deref(), Some("trail"));
        assert_eq!(app.identifier.as_deref(), Some("com.example.old"));
    }

    #[test]
    fn a_version_in_the_env_is_read_and_written_there() {
        let env = "APP_NAME=Trail\nNATIVE_APP_VERSION=1.2.3 # both stores\nDB_PASSWORD=x\n";
        let app = LaraNativeApp::from_files(env, "{}").unwrap();
        assert_eq!(app.version_file(), ".env");
        assert_eq!(app.project_version(true), Some(version("1.2.3", "1002003")));
        assert_eq!(app.project_version(false), Some(version("1.2.3", "1.2.3")));

        // The number the version gives anyway needs no line of its own.
        assert_eq!(
            app.with_version(env, &version("1.3.0", "1003000"), true)
                .unwrap(),
            "APP_NAME=Trail\nNATIVE_APP_VERSION=1.3.0\nDB_PASSWORD=x\n"
        );
        assert_eq!(
            app.with_version(env, &version("1.3.0", "1.3.0"), false)
                .unwrap(),
            "APP_NAME=Trail\nNATIVE_APP_VERSION=1.3.0\nDB_PASSWORD=x\n"
        );
        let numbered = app
            .with_version(env, &version("1.3.0", "14"), true)
            .unwrap();
        assert_eq!(
            numbered,
            "APP_NAME=Trail\nNATIVE_APP_VERSION=1.3.0\nNATIVE_APP_VERSION_CODE=14\nDB_PASSWORD=x\n"
        );

        let app = LaraNativeApp::from_files(&numbered, "{}").unwrap();
        for android in [true, false] {
            assert_eq!(app.project_version(android), Some(version("1.3.0", "14")));
            assert_eq!(app.build_for("2.0.0", android).as_deref(), Some("14"));
        }
        let next = app
            .with_version(&numbered, &version("1.3.1", "15"), false)
            .unwrap();
        assert!(next.contains("NATIVE_APP_VERSION_CODE=15\n"), "{next}");
        assert!(
            app.with_version(&numbered, &version("1.3.1", "1.3.1"), false)
                .is_err()
        );
        assert!(
            app.with_version(&numbered, &version("1.3", "15"), true)
                .is_err()
        );
    }

    #[test]
    fn a_version_only_in_the_shell_is_written_there() {
        let config = r#"{"version":"1.0.4","bundle":{"android":{"versionCode":1004},"iOS":{"bundleVersion":"1004"}}}"#;
        let app = LaraNativeApp::from_files("APP_NAME=Trail\n", config).unwrap();
        assert_eq!(app.version_file(), "native/tauri.conf.json");
        assert_eq!(app.project_version(true), Some(version("1.0.4", "1004")));
        let written = app
            .with_version(config, &version("1.0.5", "1005"), true)
            .unwrap();
        let app = LaraNativeApp::from_files("", &written).unwrap();
        assert_eq!(app.project_version(true), Some(version("1.0.5", "1005")));
        assert_eq!(app.project_version(false), Some(version("1.0.5", "1005")));
    }

    #[test]
    fn a_release_adds_its_code_to_the_projects_own_record() {
        let host = r#"{"key":"public","builds":{"1002003":{"version":"1.2.3","ios":"aaa"}}}"#;
        let built = r#"{"key":"public","builds":{"1002003":{"version":"1.2.3","ios":"stale","android":"bbb"}}}"#;
        let release = version("1.2.3", "1002003");
        let updated = record_laranative_release(host, built, &release, true).unwrap();
        let updated: serde_json::Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(updated["builds"]["1002003"]["android"], "bbb");
        assert_eq!(
            updated["builds"]["1002003"]["ios"], "aaa",
            "another release's"
        );
        assert_eq!(
            record_laranative_release(&updated.to_string(), built, &release, true),
            None
        );
        // What this build has turned off is off for the release, which both platforms share.
        let host = r#"{"builds":{"1002003":{"version":"1.2.3","translations":true,"android":"bbb","ios":"aaa"}}}"#;
        let updated = record_laranative_release(host, built, &release, true).unwrap();
        let updated: serde_json::Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(
            updated["builds"]["1002003"],
            serde_json::json!({"version": "1.2.3", "android": "bbb", "ios": "aaa"})
        );
        // It adds its own lines to the file LaraNative wrote, and changes no others.
        let before = "{\n    \"url\": \"https://example.com\",\n    \"key\": \"public\",\n    \"builds\": {\n        \"9\": {\n            \"version\": \"0.9.0\",\n            \"ios\": \"aaa\"\n        }";
        let after = "\n    }\n}\n";
        let later = r#"{"url":"https://example.com","key":"public","builds":{"8":{"version":"0.8.0","android":"debug"},"10":{"version":"1.0.0","native_only":true,"translations":true,"android":"bbb"}}}"#;
        assert_eq!(
            record_laranative_release(
                &format!("{before}{after}"),
                later,
                &version("1.0.0", "10"),
                true
            )
            .unwrap(),
            format!(
                "{before},\n        \"10\": {{\n            \"version\": \"1.0.0\",\n            \"native_only\": true,\n            \"translations\": true,\n            \"android\": \"bbb\"\n        }}{after}"
            )
        );
        // An iOS build numbered by its version is recorded under the version's own number.
        let host = r#"{"key":"public","builds":{}}"#;
        assert!(
            record_laranative_release(host, built, &version("1.2.3", "1.2.3"), false).is_some()
        );
        assert_eq!(
            record_laranative_release(host, built, &version("1.2.4", "1002004"), true),
            None
        );
    }

    #[test]
    fn a_release_is_for_phones_and_a_debug_build_for_emulators_too() {
        use AndroidArchitecture::*;
        assert_eq!(android_architectures(&[], true), [Aarch64]);
        assert_eq!(android_architectures(&[], false), [Aarch64, X86_64]);
        assert_eq!(
            android_architectures(&[X86_64, Aarch64, X86_64], true),
            [Aarch64, X86_64]
        );
        assert_eq!(
            serde_json::to_string(&[Aarch64, Armv7, X86_64, I686]).unwrap(),
            r#"["aarch64","armv7","x86_64","i686"]"#
        );
    }

    #[test]
    fn android_leaves_rust_and_gradle_compilation_to_the_tauri_cli() {
        let workspace = "/root/Trail builds";
        let architectures = android_architectures(&[], false);
        assert_eq!(
            android_build(&layout(false), workspace, true, false, &architectures),
            "(cd '/root/Trail builds/native' && cargo-tauri tauri android build --ci --apk --debug --target aarch64 --target x86_64)"
        );
        let architectures = android_architectures(&[], true);
        assert_eq!(
            android_build(&layout(true), workspace, false, true, &architectures),
            "export CARGO_PROFILE_RELEASE_STRIP=symbols\n(cd '/root/Trail builds/native' && cargo-tauri tauri android build --ci --apk --aab --target aarch64 --features native-only)"
        );
    }

    #[test]
    fn a_simulator_build_is_for_the_one_processor_tauri_compiles_for() {
        let app = layout(false);
        assert_eq!(
            simulator_architectures(&app, UnsignedBuildTarget::Simulator),
            " ARCHS=x86_64"
        );
        assert_eq!(
            simulator_architectures(&app, UnsignedBuildTarget::DeviceSdk),
            ""
        );
        let other = ProjectLayout::capacitor_default();
        assert_eq!(
            simulator_architectures(&other, UnsignedBuildTarget::Simulator),
            ""
        );
    }

    #[test]
    fn ios_starts_the_session_in_the_native_shell() {
        let workspace = "/Users/b/Trail's builds";
        let script = ios_session(
            &layout(true),
            workspace,
            false,
            Some(&version("1.2.3", "1.2.3")),
            false,
        );
        assert_parses(&script);
        assert!(script.contains("exec cargo-tauri tauri ios build --open --ci --no-sign --features native-only --config "), "{script}");
        assert!(
            script.contains("laranative build ios --native-only"),
            "{script}"
        );
        assert!(
            script.contains("export NATIVE_APP_VERSION='1.2.3'"),
            "{script}"
        );
        assert!(
            !script.contains("export NATIVE_APP_VERSION_CODE"),
            "{script}"
        );
        assert!(
            script.contains("native/gen/apple/.tauri/cli-options-server.json'"),
            "{script}"
        );
        let prepared = ios_session(&layout(false), workspace, true, None, true);
        assert_parses(&prepared);
        assert!(!prepared.contains("laranative build"), "{prepared}");
        assert!(!prepared.contains("STRIP"), "{prepared}");
        // Without a version asked for, the build number is the one the project sets.
        assert!(script.contains("ios_build='1.2.3'\n"), "{script}");
        assert!(prepared.contains("ios_build=''\n"), "{prepared}");
        assert!(
            prepared.contains("-replace CFBundleVersion -string \"$ios_build\" '/Users/b/Trail'"),
            "{prepared}"
        );
        assert!(
            ios_session(
                &ProjectLayout::capacitor_default(),
                workspace,
                true,
                None,
                true
            )
            .is_empty()
        );
    }

    #[test]
    fn every_shell_that_runs_the_scripts_can_read_them() {
        let architectures = android_architectures(&[], true);
        for macos in [true, false] {
            let architectures = if macos { &[][..] } else { &architectures[..] };
            let script = tools_preparation(
                &layout(false),
                "/Users/b/Trail's builds",
                &tools(macos),
                architectures,
            );
            assert_parses(&script);
            assert!(script.contains(LARANATIVE_VERSION), "{script}");
            assert!(!script.contains("cargo install"), "{script}");
            assert_parses(&sync_script(
                &layout(false),
                "/Users/b/Trail's builds",
                &tools(macos),
                architectures,
                Some(&version("1.2.3", "14")),
            ));
        }
        assert_parses(CARGO_STAND_IN);
        assert_parses(&native_prepare(
            &layout(false),
            Path::new("/Users/b/Trail's builds"),
        ));
        assert_parses(&native_session(
            &layout(false),
            Path::new("/Users/b/Trail's builds"),
            true,
        ));
        assert_eq!(
            tools_preparation(&ProjectLayout::capacitor_default(), "/w", &tools(true), &[]),
            ""
        );
    }

    /// Runs the step before Gradle with stand-ins for `laranative` and `cargo`, as the builder
    /// would: LaraNative asks for a Tauri build, and gets a file where it looks for one.
    #[test]
    fn the_app_is_prepared_by_its_own_laranative_without_building_it_twice() {
        use crate::test_scripts::write_runnable;

        let root = crate::test_scripts::fixture_dir("laranative-prepare");
        let bin = root.join("bin");
        let app = root.join("Trail's builds");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(app.join("native")).unwrap();
        fs::write(
            app.join("Cargo.toml"),
            "[dependencies]\nlaravel-rust = \"0.7\"\n",
        )
        .unwrap();
        write_runnable(
            &bin.join("cargo"),
            "#!/bin/sh\nprintf 'cargo %s\\n' \"$*\" >> \"$CALLS\"\n",
        );
        write_runnable(
            &bin.join("laranative"),
            r#"#!/bin/sh
printf 'laranative %s %s\n' "$*" "$NATIVE_APP_VERSION_CODE" >> "$CALLS"
cat >> "$CALLS"
npm run build || exit 1
cargo metadata
cd native && cargo tauri android build --apk || exit 1
test -f gen/android/app/build/outputs/buildbridge/unbuilt.apk || exit 1
echo '  + native/gen/android'
if test -n "${FAIL:-}"; then echo 'the reason' >&2; exit 3; fi
"#,
        );
        let calls = root.join("calls");
        let run = |fail: &str| {
            let script = format!(
                "set -eu\nphase() {{ :; }}\n{}\necho after",
                sync_script(
                    &layout(true),
                    app.to_str().unwrap(),
                    &tools(false),
                    &android_architectures(&[], true),
                    Some(&version("1.2.3", "14")),
                )
            );
            let mut child = Command::new("/bin/sh")
                .args(["-c", &script])
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("CALLS", &calls)
                .env("FAIL", fail)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(b"a secret").ok();
            child.wait_with_output().unwrap()
        };
        let output = run("");
        let shown = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(shown, "  + native/gen/android\nafter\n");
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "laranative build android --target aarch64 --native-only 14\ncargo metadata\n"
        );
        assert!(
            !app.join("native/gen/android/app/build/outputs/buildbridge")
                .exists()
        );

        let output = run("yes");
        assert_eq!(output.status.code(), Some(3));
        assert!(String::from_utf8_lossy(&output.stderr).contains("the reason"));

        // A Tauri shell in a workspace that only names Laravel, as LaraNative's own is, is not a
        // Laravel app's: what it has generated is built as it is.
        fs::remove_file(&calls).unwrap();
        fs::write(
            app.join("Cargo.toml"),
            "[workspace.dependencies]\nlaravel-rust = \"0.7\"\n",
        )
        .unwrap();
        let output = run("");
        assert!(output.status.success(), "{output:?}");
        assert!(!calls.exists());
        // And generated by Tauri alone when it is not there.
        fs::remove_dir_all(app.join("native/gen")).unwrap();
        write_runnable(
            &bin.join("cargo-tauri"),
            "#!/bin/sh\nprintf 'cargo-tauri %s\\n' \"$*\" >> \"$CALLS\"\npod install && brew --version\n",
        );
        let output = run("");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "cargo-tauri tauri android init --ci\n"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
