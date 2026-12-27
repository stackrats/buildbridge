//! Reading xcodebuild output: phases, diagnostics, retry hints, and redaction.

use super::*;

pub(crate) fn apple_project_phase(value: &str) -> Option<AppleProjectPhase> {
    match value {
        "preparing_tools" => Some(AppleProjectPhase::PreparingTools),
        "preparing_platform" => Some(AppleProjectPhase::PreparingPlatform),
        "installing_dependencies" => Some(AppleProjectPhase::InstallingDependencies),
        "building_web_assets" => Some(AppleProjectPhase::BuildingWebAssets),
        "syncing_ios" => Some(AppleProjectPhase::SyncingIos),
        "resolving_pods" => Some(AppleProjectPhase::ResolvingPods),
        "building" => Some(AppleProjectPhase::Building),
        "completed" => Some(AppleProjectPhase::Completed),
        _ => None,
    }
}

pub(crate) fn apple_platform_progress(value: &str) -> Option<(u64, u64, &'static str)> {
    let value = value.strip_prefix("__BUILDBRIDGE_PLATFORM_PROGRESS__:")?;
    let mut values = value.splitn(3, ':');
    let completed_bytes: u64 = values.next()?.parse().ok()?;
    let total_bytes: u64 = values.next()?.parse().ok()?;
    let detail = match values.next()? {
        "locating" => "Apple is locating the matching iOS Simulator platform",
        "downloading" => "Downloading Apple's iOS Simulator platform",
        "installing" => "Simulator downloaded; macOS is installing and registering it",
        _ => return None,
    };

    Some((completed_bytes.min(total_bytes), total_bytes, detail))
}

/// What names a failure on either platform: the Rust compiler's numbered errors, and a package
/// manager's refusal of a lockfile, which it follows with its help.
pub(crate) fn shared_build_log_is_diagnostic(normalized: &str) -> bool {
    normalized.starts_with("error[")
        || normalized.contains("err_pnpm")
        || normalized.contains("can only install packages when your package.json")
}

pub(crate) fn apple_build_log_is_diagnostic(line: &str) -> bool {
    let normalized = line.to_ascii_lowercase();

    shared_build_log_is_diagnostic(&normalized)
        || normalized.starts_with("error:")
        || normalized.contains(": error:")
        || normalized.starts_with("make: ***")
        || normalized.contains("extconf failed")
        || normalized.contains("mkmf.rb can't find header files")
        || normalized.contains("com.apple.actool.errors")
        || normalized.contains("failed with a nonzero exit code")
        || normalized.starts_with("** build failed **")
        || normalized.starts_with("the following build commands failed:")
        || normalized.trim_start().starts_with("compileassetcatalog")
}

/// What a failed guest build reports: every diagnostic line kept during the run, then the last
/// lines the guest printed so the failing command is named even when its output matches no
/// known diagnostic shape. Lines already in the tail are not repeated.
pub(crate) fn build_failure_context(diagnostic_lines: &[String], output_tail: &[String]) -> String {
    let tail = &output_tail[output_tail
        .len()
        .saturating_sub(APPLE_BUILD_FAILURE_TAIL_LINES)..];

    diagnostic_lines
        .iter()
        .filter(|line| !tail.contains(line))
        .chain(tail.iter())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where the pinned toolchain lives under the guest home directory. Every guest recipe derives
/// its paths from here so the test build and the signed archive agree.
pub(crate) struct GuestToolchain {
    pub(crate) tools: String,
    pub(crate) node_root: String,
    pub(crate) pnpm: String,
    pub(crate) ruby_root: String,
    pub(crate) gem_home: String,
    pub(crate) pod: String,
    pub(crate) developer_dir: String,
    /// The `PATH` the recipes export: pinned tools first, then only Apple's system directories.
    pub(crate) path: String,
    /// The synchronized project the recipes build.
    pub(crate) workspace: String,
}

impl GuestToolchain {
    /// The same tools as the recipes see them.
    pub(crate) fn recipe_tools(&self) -> crate::recipes::RecipeTools {
        crate::recipes::RecipeTools {
            tools: self.tools.clone(),
            node_root: self.node_root.clone(),
            pnpm: self.pnpm.clone(),
            pod: Some(self.pod.clone()),
            macos: true,
        }
    }
}

pub(crate) fn guest_toolchain(guest_home: &str) -> GuestToolchain {
    let tools = format!("{guest_home}/.buildbridge/tools");
    let node_root = format!("{tools}/node-v{NODE_VERSION}-darwin-x64");
    let ruby_root = format!("{tools}/portable-ruby/{PORTABLE_RUBY_VERSION}");
    let gem_home = format!("{tools}/gems-ruby-{PORTABLE_RUBY_VERSION}");
    let path = format!(
        "{node_root}/bin:{tools}/pnpm/node_modules/.bin:{ruby_root}/bin:{gem_home}/bin:/usr/bin:/bin:/usr/sbin:/sbin"
    );

    GuestToolchain {
        pnpm: format!("{tools}/pnpm/node_modules/.bin/pnpm"),
        pod: format!("{gem_home}/bin/pod"),
        developer_dir: format!("{guest_home}/Applications/Xcode.app/Contents/Developer"),
        tools,
        node_root,
        ruby_root,
        gem_home,
        path,
        workspace: format!("{guest_home}/BuildBridge/workspaces/active"),
    }
}

/// Installs whatever of the guest toolchain is missing — Node, pnpm, portable Ruby, CocoaPods —
/// idempotently, with every download pinned by SHA-256. Every guest script that runs the
/// project's tools starts with this, so a guest prepared under an older layout, or a fresh
/// clone, heals itself instead of failing where the tool is first used.
pub(crate) fn guest_tools_preparation(
    toolchain: &GuestToolchain,
    javascript: bool,
    cocoapods: bool,
) -> String {
    let GuestToolchain {
        tools,
        node_root,
        pnpm,
        ruby_root,
        gem_home,
        pod,
        workspace,
        ..
    } = toolchain;
    let node_name = format!("node-v{NODE_VERSION}-darwin-x64");
    let node_archive = format!("{tools}/{node_name}.tar.gz");
    let ruby_archive = format!("{tools}/portable-ruby-{PORTABLE_RUBY_VERSION}.tar.gz");
    // Each tool is downloaded only for a project that uses it: a native Xcode project needs
    // neither Node nor CocoaPods, and a project without a Podfile needs no Ruby. A download
    // the recipe never calls is one more thing that can fail on a slow network.
    let node = if javascript {
        format!(
            r#"if /bin/test ! -x "{node_root}/bin/node"; then
    /bin/rm -rf "{node_root}" "{node_archive}"
    /usr/bin/curl --fail --location --show-error --silent "https://nodejs.org/dist/v{NODE_VERSION}/{node_name}.tar.gz" --output "{node_archive}"
    /usr/bin/shasum -a 256 "{node_archive}" | /usr/bin/grep -q "^{NODE_DARWIN_X64_SHA256}  "
    /usr/bin/tar -xzf "{node_archive}" -C "{tools}"
    /bin/rm -f "{node_archive}"
fi
if /bin/test ! -x "{pnpm}"; then
    "{node_root}/bin/npm" install --prefix "{tools}/pnpm" "pnpm@{PNPM_VERSION}" --no-audit --no-fund
fi
"#
        )
    } else {
        String::new()
    };
    let pods = if cocoapods {
        format!(
            r#"if /bin/test ! -x "{ruby_root}/bin/ruby"; then
    /bin/rm -rf "{ruby_root}" "{ruby_archive}"
    /usr/bin/curl --fail --location --show-error --silent "https://github.com/Homebrew/homebrew-portable-ruby/releases/download/{PORTABLE_RUBY_VERSION}/portable-ruby-{PORTABLE_RUBY_VERSION}.el_capitan.bottle.tar.gz" --output "{ruby_archive}"
    /usr/bin/shasum -a 256 "{ruby_archive}" | /usr/bin/grep -q "^{PORTABLE_RUBY_DARWIN_X64_SHA256}  "
    /usr/bin/tar -xzf "{ruby_archive}" -C "{tools}"
    /bin/rm -f "{ruby_archive}"
    /bin/test -x "{ruby_root}/bin/ruby"
fi
if /bin/test ! -x "{pod}"; then
    /bin/rm -rf "{gem_home}" "{tools}/gems"
    "{ruby_root}/bin/gem" install cocoapods --version "{COCOAPODS_VERSION}" --no-document
    /bin/test -x "{pod}"
fi
"#
        )
    } else {
        String::new()
    };
    format!(
        r#"/bin/mkdir -p "{tools}"
{node}{pods}# Xcode's DerivedData and the env file live under the workspace's .buildbridge; a tool that
# honours ignore files, such as Tailwind's content scanner, must not crawl the build output.
/bin/mkdir -p "{workspace}/.buildbridge"
/usr/bin/printf '*\n' > "{workspace}/.buildbridge/.gitignore""#
    )
}

pub(crate) fn apple_build_retry_detail(value: &str) -> Option<&'static str> {
    match value {
        "__BUILDBRIDGE_BUILD_RETRY__:platform" => {
            Some("Verifying the new Simulator runtime before one automatic retry")
        }
        "__BUILDBRIDGE_BUILD_RETRY__:platform_missing" => {
            Some("Installing the iOS platform Xcode asked for, then building again")
        }
        _ => None,
    }
}

pub(crate) fn phase_detail(phase: AppleProjectPhase) -> &'static str {
    match phase {
        AppleProjectPhase::Snapshotting => "Creating the source snapshot",
        AppleProjectPhase::Transferring => "Synchronizing source",
        AppleProjectPhase::Extracting => "Preparing the guest workspace",
        AppleProjectPhase::PreparingTools => "Preparing the build tools",
        AppleProjectPhase::PreparingPlatform => {
            "Downloading and installing Apple's iOS Simulator platform"
        }
        AppleProjectPhase::InstallingDependencies => "Installing the project's dependencies",
        AppleProjectPhase::BuildingWebAssets => "Building web assets",
        AppleProjectPhase::SyncingIos => "Preparing the iOS project",
        AppleProjectPhase::ResolvingPods => "Resolving CocoaPods",
        AppleProjectPhase::Building => "Compiling the unsigned iOS app",
        AppleProjectPhase::Completed => "Unsigned test build complete",
    }
}

/// A line as the log keeps it: without control characters or the colours some tools, Cargo among
/// them, write even where nobody asked for any.
pub(crate) fn sanitize_build_log_line(line: &str) -> String {
    let mut plain = String::new();
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' {
            // An escape, `[`, its parameters, and the letter that says what it does.
            if characters.next_if_eq(&'[').is_some() {
                while characters.next_if(|c| matches!(c, ' '..='?')).is_some() {}
                characters.next_if(|c| matches!(c, '@'..='~'));
            }
        } else if !character.is_control() || character == '\t' {
            plain.push(character);
        }
    }
    plain
        .chars()
        .take(1_000)
        .collect::<String>()
        .trim()
        .to_string()
}
