//! The project workspace: snapshot, transfer, sync, web assets, and progress events.

use super::*;

/// A build's environment, rendered twice because its two readers quote differently: Vite's
/// dotenv loader reads `.env.production.local`, and the guest build shell sources `env.sh`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestEnvFiles {
    pub dotenv: String,
    pub shell: String,
}

/// Said in the log of every sync that sends any of a project's `.env`.
pub(crate) const PROJECT_ENV_NOTE: &str = "The app's name, its languages, and its NATIVE_ and VITE_ settings go from .env, because they are built into the app. Nothing else in the file is sent.";

/// Replaces the guest's copy of the project with a snapshot of the approved folder. A project
/// whose own settings are built into the app sends those, already picked out of its `.env`, as
/// `project_env`; the rest of that file is never read into a snapshot.
#[allow(clippy::too_many_arguments)]
pub fn sync_apple_workspace<F>(
    workspace_path: &Path,
    layout: &ProjectLayout,
    env: Option<&GuestEnvFiles>,
    project_env: Option<&str>,
    ssh_port: u16,
    username: &str,
    identity_path: &Path,
    known_hosts_path: &Path,
    mut on_progress: F,
) -> Result<WorkspaceSyncResult, ProviderError>
where
    F: FnMut(AppleProjectProgress),
{
    validate_guest_operation(ssh_port, username, identity_path, known_hosts_path)?;
    let workspace_path = validate_apple_project(workspace_path, layout)?;

    let started_at = Instant::now();
    on_progress(apple_progress(
        AppleProjectPhase::Snapshotting,
        0,
        0,
        started_at,
        "Inspecting the approved project and excluding local dependencies and secrets.",
        None,
    ));
    let mut exclusions = SnapshotExclusions::for_layout(layout);
    let (source_file_count, source_bytes) =
        inspect_snapshot_tree(&workspace_path, &mut exclusions)?;
    let temporary_archive = TemporaryArchive::new();
    create_workspace_archive(&workspace_path, &temporary_archive.0, &exclusions)?;
    let archive_bytes = fs::metadata(&temporary_archive.0)
        .map_err(|error| {
            ProviderError::GuestBridge(format!("could not inspect the source snapshot: {error}"))
        })?
        .len();
    let snapshot_sha256 = snapshot_sha256(&temporary_archive.0)?;

    let guest_root = format!("/Users/{username}/BuildBridge/workspaces");
    let guest_workspace = format!("{guest_root}/active");
    let guest_staging = format!("{guest_root}/active.incoming");
    let guest_archive = format!("{guest_root}/active.tar.gz");
    let guest_env = format!("{guest_root}/active.env");
    let guest_env_shell = format!("{guest_root}/active.env.sh");
    let prepare = format!(
        "/bin/mkdir -p '{guest_root}'; /bin/rm -rf '{guest_staging}'; /bin/rm -f '{guest_archive}' '{guest_env}' '{guest_env_shell}'"
    );
    run_guest_command(
        ssh_port,
        username,
        identity_path,
        known_hosts_path,
        &prepare,
    )?;
    stream_workspace_archive(
        &temporary_archive.0,
        archive_bytes,
        ssh_port,
        username,
        identity_path,
        known_hosts_path,
        &guest_archive,
        started_at,
        &mut on_progress,
    )?;

    // The environment travels the same pinned channel as the source, as owner-only files that
    // land next to it: one for Vite, one for the build shell. Never as command arguments.
    if let Some(env) = env {
        stream_bytes_to_guest(
            env.dotenv.as_bytes(),
            ssh_port,
            username,
            identity_path,
            known_hosts_path,
            &guest_env,
            "env file",
        )?;
        stream_bytes_to_guest(
            env.shell.as_bytes(),
            ssh_port,
            username,
            identity_path,
            known_hosts_path,
            &guest_env_shell,
            "env script",
        )?;
    }

    on_progress(apple_progress(
        AppleProjectPhase::Extracting,
        archive_bytes,
        archive_bytes,
        started_at,
        "Extracting the bounded snapshot into the buildbridge guest workspace.",
        None,
    ));
    let checks = extraction_checks(layout, &guest_staging);
    let extract = format!(
        "set -eu; /bin/mkdir -p '{guest_staging}'; /usr/bin/tar -xzf '{guest_archive}' -C '{guest_staging}'; {checks}/bin/rm -rf '{guest_workspace}.previous'; if /bin/test -d '{guest_workspace}'; then /bin/mv '{guest_workspace}' '{guest_workspace}.previous'; fi; /bin/mv '{guest_staging}' '{guest_workspace}'; if /bin/test -f '{guest_env}'; then /bin/mv '{guest_env}' '{guest_workspace}/.env.production.local'; /bin/chmod 600 '{guest_workspace}/.env.production.local'; fi; if /bin/test -f '{guest_env_shell}'; then /bin/mkdir -p '{guest_workspace}/.buildbridge'; /bin/mv '{guest_env_shell}' '{guest_workspace}/.buildbridge/env.sh'; /bin/chmod 600 '{guest_workspace}/.buildbridge/env.sh'; fi; /bin/rm -f '{guest_archive}'; /bin/rm -rf '{guest_workspace}.previous'"
    );
    run_guest_command(
        ssh_port,
        username,
        identity_path,
        known_hosts_path,
        &extract,
    )?;
    if let Some(project_env) = project_env {
        on_progress(apple_progress(
            AppleProjectPhase::Extracting,
            archive_bytes,
            archive_bytes,
            started_at,
            "Sending the project's own settings to the guest workspace.",
            Some(PROJECT_ENV_NOTE.to_string()),
        ));
        stream_bytes_to_guest(
            project_env.as_bytes(),
            ssh_port,
            username,
            identity_path,
            known_hosts_path,
            &format!("{guest_workspace}/.env"),
            "project settings",
        )?;
    }

    Ok(WorkspaceSyncResult {
        guest_path: guest_workspace,
        snapshot_sha256,
        source_file_count,
        source_bytes,
        archive_bytes,
    })
}

/// The project as the layout describes it, on the host, before a snapshot is taken: the
/// package for a JavaScript project, the Xcode project and its Podfile for every kind but
/// Expo, whose native project is written where the build runs.
pub(crate) fn validate_apple_project(
    workspace_path: &Path,
    layout: &ProjectLayout,
) -> Result<PathBuf, ProviderError> {
    validate_layout(layout)?;
    let workspace_path = fs::canonicalize(workspace_path).map_err(|error| {
        ProviderError::GuestBridge(format!("the approved project is unavailable: {error}"))
    })?;
    let ios = layout.ios.as_ref().ok_or_else(|| {
        ProviderError::GuestBridge("the approved project has no iOS project".to_string())
    })?;
    if !workspace_path.is_dir() {
        return Err(ProviderError::GuestBridge(
            "the approved project is not a directory".to_string(),
        ));
    }
    validate_package(&workspace_path, layout).map_err(ProviderError::GuestBridge)?;
    if !layout.kind.generates_native_projects() {
        if !workspace_path.join(&ios.project).is_dir() {
            return Err(ProviderError::GuestBridge(format!(
                "the approved project must contain {}",
                ios.project
            )));
        }
        if let Some(podfile_dir) = &ios.podfile_dir
            && !workspace_path
                .join(join_relative(podfile_dir, "Podfile"))
                .is_file()
        {
            return Err(ProviderError::GuestBridge(format!(
                "the approved project must contain {}",
                join_relative(podfile_dir, "Podfile")
            )));
        }
    }
    Ok(workspace_path)
}

/// A JavaScript project has its package. A LaraNative app may have none, and its approval says
/// which, since a frontend added afterwards would be left out of the build without a word.
pub(crate) fn validate_package(workspace: &Path, layout: &ProjectLayout) -> Result<(), String> {
    let has_package = workspace.join("package.json").is_file();
    if layout.kind == ProjectKind::LaraNative && has_package != layout.package_manager.is_some() {
        return Err(format!(
            "the project {} package.json since it was approved; approve the project again",
            if has_package { "gained" } else { "lost" }
        ));
    }
    if layout.uses_javascript() && !has_package {
        return Err("the approved project must contain package.json".to_string());
    }
    Ok(())
}

/// What the extraction asserts about the snapshot it just unpacked, as shell.
pub(crate) fn extraction_checks(layout: &ProjectLayout, staging: &str) -> String {
    let mut checks = String::new();
    if layout.uses_javascript() {
        checks.push_str(&format!(
            "/bin/test -f {}; ",
            shell_single_quote(&format!("{staging}/package.json"))
        ));
    }
    if !layout.kind.generates_native_projects() {
        if let Some(ios) = &layout.ios {
            checks.push_str(&format!(
                "/bin/test -d {}; ",
                shell_single_quote(&join_relative(staging, &ios.project))
            ));
        }
        // A project that commits no wrapper is built with the Gradle the toolchain supplies.
        if let Some(android) = layout.android.as_ref().filter(|android| android.wrapper) {
            let wrapper = shell_single_quote(&join_relative(
                staging,
                &join_relative(&android.root, "gradlew"),
            ));
            checks.push_str(&format!(
                "/bin/test -f {wrapper}; /bin/chmod 755 {wrapper}; "
            ));
        }
    }
    checks
}

/// Sources the environment a sync or a rebuild wrote, so a build reads it, as shell to put in
/// front of a command.
pub(crate) fn guest_env_source(workspace_root: &str, layout: &ProjectLayout) -> String {
    let env = shell_single_quote(&format!("{workspace_root}/.buildbridge/env.sh"));
    let tools_path = if layout.kind == ProjectKind::LaraNative {
        crate::laranative::guest_tools_path()
    } else {
        String::new()
    };
    format!("if /bin/test -f {env}; then . {env}; fi; {tools_path}")
}

pub(crate) fn validate_guest_operation(
    ssh_port: u16,
    username: &str,
    identity_path: &Path,
    known_hosts_path: &Path,
) -> Result<(), ProviderError> {
    if !valid_guest_username(username) {
        return Err(ProviderError::GuestBridge(
            "the macOS short username is invalid".to_string(),
        ));
    }
    if ssh_port < 1024 || !identity_path.is_file() || !known_hosts_path.is_file() {
        return Err(ProviderError::GuestBridge(
            "the pinned macOS guest connection is not configured".to_string(),
        ));
    }

    Ok(())
}

/// What a snapshot leaves out: the names every project uses for dependencies, outputs, caches
/// and secrets, and the output directories the layout names. Gradle's `build` directories are
/// added as the walk finds the scripts beside them, so every module's output stays behind
/// without a directory merely called `build` being taken for one.
#[derive(Debug, Clone, Default)]
pub struct SnapshotExclusions {
    prefixes: Vec<String>,
    keep_native_dist: bool,
}

impl SnapshotExclusions {
    pub fn for_layout(layout: &ProjectLayout) -> Self {
        let mut prefixes = Vec::new();
        if let Some(android) = &layout.android {
            prefixes.push(join_relative(&android.root, "local.properties"));
            prefixes.push(join_relative(&android.root, "build"));
            prefixes.push(join_relative(&android.module_relative(), "build"));
        }
        if let Some(ios) = &layout.ios {
            prefixes.push(join_relative(&ios.container_dir(), "build"));
        }
        if layout.kind == ProjectKind::Flutter {
            prefixes.push("build".to_string());
        }
        let keep_native_dist = layout.kind == ProjectKind::LaraNative;
        if keep_native_dist {
            prefixes.push("target".to_string());
            prefixes.push("native/target".to_string());
            prefixes.push("native/gen/android/.tauri".to_string());
            prefixes.push("native/gen/apple/.tauri".to_string());
            prefixes.push("native/gen/apple/Externals".to_string());
            if let Some(android) = &layout.android {
                prefixes.push(join_relative(
                    &android.module_relative(),
                    "src/main/jniLibs",
                ));
            }
        }
        let mut exclusions = Self {
            prefixes: Vec::new(),
            keep_native_dist,
        };
        for prefix in prefixes {
            exclusions.add(prefix);
        }
        exclusions
    }

    fn add(&mut self, prefix: String) {
        if !prefix.is_empty() && !self.prefixes.contains(&prefix) {
            self.prefixes.push(prefix);
        }
    }
}

/// A directory named `build` beside a Gradle script is Gradle's output.
fn gradle_output_directory(root: &Path, relative: &Path) -> bool {
    if relative.file_name().and_then(|name| name.to_str()) != Some("build") {
        return false;
    }
    let parent = root.join(relative.parent().unwrap_or(Path::new("")));
    [
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
    ]
    .iter()
    .any(|script| parent.join(script).is_file())
}

pub(crate) fn inspect_snapshot_tree(
    root: &Path,
    exclusions: &mut SnapshotExclusions,
) -> Result<(u64, u64), ProviderError> {
    fn visit(
        root: &Path,
        directory: &Path,
        exclusions: &mut SnapshotExclusions,
        files: &mut u64,
        bytes: &mut u64,
    ) -> Result<(), ProviderError> {
        for entry in fs::read_dir(directory).map_err(|error| {
            ProviderError::GuestBridge(format!("could not inspect the approved project: {error}"))
        })? {
            let entry = entry.map_err(|error| {
                ProviderError::GuestBridge(format!("could not inspect a project entry: {error}"))
            })?;
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path);
            if snapshot_path_excluded(relative, exclusions) {
                continue;
            }
            if path.is_dir()
                && (gradle_output_directory(root, relative)
                    || (exclusions.keep_native_dist
                        && relative.file_name() == Some(std::ffi::OsStr::new("dist"))
                        && relative != Path::new("native/dist")))
            {
                exclusions.add(relative.to_string_lossy().replace('\\', "/"));
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(|error| {
                ProviderError::GuestBridge(format!("could not inspect {}: {error}", path.display()))
            })?;
            if metadata.file_type().is_symlink() {
                return Err(ProviderError::GuestBridge(format!(
                    "the project contains a symbolic link outside excluded dependency folders: {}",
                    relative.display()
                )));
            }
            if metadata.is_dir() {
                visit(root, &path, exclusions, files, bytes)?;
            } else if metadata.is_file() {
                *files += 1;
                *bytes = bytes.saturating_add(metadata.len());
                if *files > APPLE_WORKSPACE_MAX_FILES || *bytes > APPLE_WORKSPACE_MAX_BYTES {
                    return Err(ProviderError::GuestBridge(
                        "the project snapshot exceeds the 50,000 file or 2 GiB safety limit"
                            .to_string(),
                    ));
                }
            } else {
                return Err(ProviderError::GuestBridge(format!(
                    "the project contains an unsupported filesystem entry: {}",
                    relative.display()
                )));
            }
        }

        Ok(())
    }

    let mut files = 0;
    let mut bytes = 0;
    visit(root, root, exclusions, &mut files, &mut bytes)?;
    Ok((files, bytes))
}

/// Directory names left out of every snapshot wherever they appear: dependencies that are
/// installed again where the build runs, the outputs and caches of every toolchain, and
/// editors' own files.
const EXCLUDED_DIRECTORY_NAMES: [&str; 17] = [
    ".git",
    ".ssh",
    ".buildbridge",
    ".pnpm-store",
    "node_modules",
    "dist",
    "coverage",
    "DerivedData",
    "xcuserdata",
    ".idea",
    ".vscode",
    ".gradle",
    "Pods",
    ".dart_tool",
    ".expo",
    ".cxx",
    ".kotlin",
];

pub(crate) fn snapshot_path_excluded(relative: &Path, exclusions: &SnapshotExclusions) -> bool {
    // `local.properties` names the SDK on the machine that made it, never on the one building.
    if exclusions
        .prefixes
        .iter()
        .any(|path| relative.starts_with(path))
    {
        return true;
    }

    let excluded_directory = relative.components().any(|component| {
        component.as_os_str().to_str().is_some_and(|name| {
            EXCLUDED_DIRECTORY_NAMES.contains(&name)
                && !(exclusions.keep_native_dist && name == "dist")
        })
    });
    if excluded_directory {
        return true;
    }

    let Some(name) = relative.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name == ".env"
        || name.starts_with(".env.")
        || matches!(
            name,
            ".npmrc"
                | ".yarnrc"
                | ".pypirc"
                | ".netrc"
                | "keystore.properties"
                | "id_rsa"
                | "id_dsa"
                | "id_ecdsa"
                | "id_ed25519"
        )
    {
        return true;
    }

    relative
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "p8" | "p12" | "pfx" | "pem" | "key" | "jks" | "keystore" | "mobileprovision"
            )
        })
}

fn workspace_archive_command(
    root: &Path,
    archive_path: &Path,
    macos: bool,
    exclusions: &SnapshotExclusions,
) -> Command {
    let mut command = Command::new(if macos { "/usr/bin/tar" } else { "tar" });
    if macos {
        // BSD tar otherwise preserves host metadata in AppleDouble entries. A source snapshot
        // must contain only the inspected project files, including when copied to Linux.
        command.args([
            "--no-mac-metadata",
            "--no-xattrs",
            "--no-acls",
            "--no-fflags",
        ]);
    }
    command.args(["-czf"]).arg(archive_path);
    for name in EXCLUDED_DIRECTORY_NAMES {
        if name != "dist" || !exclusions.keep_native_dist {
            command.arg(format!("--exclude={name}"));
        }
    }
    for prefix in &exclusions.prefixes {
        if exclusions.keep_native_dist && prefix == "dist" {
            // BSD tar ignores a leading "./" when matching exclusions. Its caret anchor
            // keeps the top-level dist out without also dropping the Tauri shell's assets.
            command.arg(if macos {
                "--exclude=^dist"
            } else {
                "--exclude=./dist"
            });
        } else {
            command.arg(format!("--exclude={prefix}"));
        }
    }
    for pattern in [
        ".env",
        ".env.*",
        ".npmrc",
        ".yarnrc",
        ".pypirc",
        ".netrc",
        "keystore.properties",
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
        // Match snapshot_path_excluded's case-insensitive signing-file extensions on both
        // GNU tar and BSD tar; GNU's --ignore-case is not portable to macOS.
        "*.[pP]8",
        "*.[pP]12",
        "*.[pP][fF][xX]",
        "*.[pP][eE][mM]",
        "*.[kK][eE][yY]",
        "*.[jJ][kK][sS]",
        "*.[kK][eE][yY][sS][tT][oO][rR][eE]",
        "*.[mM][oO][bB][iI][lL][eE][pP][rR][oO][vV][iI][sS][iI][oO][nN]",
    ] {
        command.arg(format!("--exclude={pattern}"));
    }
    command.arg("-C").arg(root).arg(".");
    command
}

pub(crate) fn create_workspace_archive(
    root: &Path,
    archive_path: &Path,
    exclusions: &SnapshotExclusions,
) -> Result<(), ProviderError> {
    let output =
        workspace_archive_command(root, archive_path, cfg!(target_os = "macos"), exclusions)
            .tracked_output()
            .map_err(|error| {
                ProviderError::GuestBridge(format!(
                    "could not run tar for the source snapshot: {error}"
                ))
            })?;
    if !output.status.success() {
        return Err(ProviderError::GuestBridge(format!(
            "could not create the source snapshot: {}",
            clean_output(&output.stderr)
        )));
    }

    Ok(())
}

pub(crate) fn snapshot_sha256(path: &Path) -> Result<String, ProviderError> {
    native_sha256(path).map_err(|error| {
        ProviderError::GuestBridge(format!("could not checksum the source snapshot: {error}"))
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_workspace_archive<F>(
    archive_path: &Path,
    total_bytes: u64,
    ssh_port: u16,
    username: &str,
    identity_path: &Path,
    known_hosts_path: &Path,
    guest_archive: &str,
    started_at: Instant,
    on_progress: &mut F,
) -> Result<(), ProviderError>
where
    F: FnMut(AppleProjectProgress),
{
    let mut archive = File::open(archive_path).map_err(|error| {
        ProviderError::GuestBridge(format!("could not open the source snapshot: {error}"))
    })?;
    let remote_command = format!("/bin/cat > '{guest_archive}'");
    let mut child = guest_ssh_command(ssh_port, username, identity_path, known_hosts_path)
        .arg(remote_command)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .tracked_spawn()
        .map_err(|error| {
            ProviderError::GuestBridge(format!("could not start source synchronization: {error}"))
        })?;
    let mut stdin = child.stdin.take().ok_or_else(|| {
        ProviderError::GuestBridge("could not open source synchronization".to_string())
    })?;
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut completed_bytes = 0;
    let mut last_progress = Instant::now() - Duration::from_secs(1);
    loop {
        let read = archive.read(&mut buffer).map_err(|error| {
            ProviderError::GuestBridge(format!("could not read the source snapshot: {error}"))
        })?;
        if read == 0 {
            break;
        }
        stdin.write_all(&buffer[..read]).map_err(|error| {
            ProviderError::GuestBridge(format!("source synchronization was interrupted: {error}"))
        })?;
        completed_bytes += read as u64;
        if last_progress.elapsed() >= Duration::from_millis(250) || completed_bytes == total_bytes {
            on_progress(apple_progress(
                AppleProjectPhase::Transferring,
                completed_bytes,
                total_bytes,
                started_at,
                "Copying the secret-filtered snapshot through the pinned SSH bridge.",
                None,
            ));
            last_progress = Instant::now();
        }
    }
    drop(stdin);
    let output = child.wait_with_output().map_err(|error| {
        ProviderError::GuestBridge(format!("could not finish source synchronization: {error}"))
    })?;
    if !output.status.success() {
        return Err(ProviderError::GuestBridge(format!(
            "the guest rejected the source snapshot: {}",
            clean_output(&output.stderr)
        )));
    }

    Ok(())
}

/// Applies a chosen env set inside the guest without a new snapshot: writes it beside the
/// source for the build to read, and for a project with web assets rebuilds them in place and
/// copies them into the iOS project again. This is what makes an env a per-build choice: the
/// source snapshot and the installed dependencies stay, only what reads the environment is
/// produced again. Refuses to continue if a committed native lockfile moves, exactly as the
/// test build would.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rebuild_web_assets_with_env<F>(
    env: &GuestEnvFiles,
    layout: &ProjectLayout,
    ssh_port: u16,
    username: &str,
    identity_path: &Path,
    known_hosts_path: &Path,
    guest_home: &str,
    started_at: Instant,
    on_progress: &mut F,
) -> Result<(), ProviderError>
where
    F: FnMut(AppleArchiveProgress),
{
    on_progress(archive_progress(
        AppleArchivePhase::BuildingWebAssets,
        0,
        0,
        started_at,
        "Applying the chosen environment and rebuilding the web assets.",
        None,
    ));
    validate_layout(layout)?;
    let root = format!("{guest_home}/BuildBridge/workspaces/active");
    let toolchain = guest_toolchain(guest_home);
    let prepare_tools = guest_tools_preparation(
        &toolchain,
        layout.uses_javascript(),
        layout
            .ios
            .as_ref()
            .is_some_and(|ios| ios.podfile_dir.is_some()),
    );
    let laranative_tools =
        crate::laranative::tools_preparation(layout, &root, &toolchain.recipe_tools(), &[]);
    let rebuild = ios_environment_rebuild_script(layout, &root, &toolchain.recipe_tools());
    let GuestToolchain {
        gem_home,
        developer_dir,
        path,
        ..
    } = &toolchain;

    run_guest_command(
        ssh_port,
        username,
        identity_path,
        known_hosts_path,
        &format!(
            "set -eu; /bin/test -d {}; /bin/mkdir -p {}",
            shell_single_quote(&root),
            shell_single_quote(&format!("{root}/.buildbridge"))
        ),
    )?;
    stream_bytes_to_guest(
        env.dotenv.as_bytes(),
        ssh_port,
        username,
        identity_path,
        known_hosts_path,
        &format!("{root}/.env.production.local"),
        "env file",
    )?;
    stream_bytes_to_guest(
        env.shell.as_bytes(),
        ssh_port,
        username,
        identity_path,
        known_hosts_path,
        &format!("{root}/.buildbridge/env.sh"),
        "env script",
    )?;

    if rebuild.is_empty() {
        on_progress(archive_progress(
            AppleArchivePhase::BuildingWebAssets,
            0,
            0,
            started_at,
            "The chosen environment is in place for the build to read.",
            None,
        ));
        return Ok(());
    }
    let script = format!(
        r#"set -u
exec 2>&1
set -e
phase() {{ /usr/bin/printf '__BUILDBRIDGE_PHASE__:%s\n' "$1"; }}
export PATH="{path}"
export GEM_HOME="{gem_home}"
export GEM_PATH="{gem_home}"
export DEVELOPER_DIR="{developer_dir}"
export LANG="en_US.UTF-8"
export CYPRESS_INSTALL_BINARY=0
{prepare_tools}
{laranative_tools}. "{root}/.buildbridge/env.sh"
cd "{root}"
{rebuild}"#
    );
    let mut child = guest_ssh_command(ssh_port, username, identity_path, known_hosts_path)
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .tracked_spawn()
        .map_err(|error| {
            ProviderError::GuestBridge(format!("could not start the web asset rebuild: {error}"))
        })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        ProviderError::GuestBridge("could not capture the web asset rebuild output".to_string())
    })?;
    let mut tail: Vec<String> = Vec::new();
    let mut lock_moved = false;
    for line in BufReader::new(stdout).lines() {
        let line = line.map_err(|error| {
            ProviderError::GuestBridge(format!("could not read the web asset rebuild: {error}"))
        })?;
        if line == "__BUILDBRIDGE_NATIVE_LOCK_UPDATED__:yes" {
            lock_moved = true;
            continue;
        }
        if line.starts_with("__BUILDBRIDGE_PHASE__:") {
            continue;
        }
        if tail.len() >= 40 {
            tail.remove(0);
        }
        tail.push(line.clone());
        on_progress(archive_progress(
            AppleArchivePhase::BuildingWebAssets,
            0,
            0,
            started_at,
            "Applying the chosen environment and rebuilding the web assets.",
            Some(line),
        ));
    }
    let status = child.wait().map_err(|error| {
        ProviderError::GuestBridge(format!("could not finish the web asset rebuild: {error}"))
    })?;
    if lock_moved {
        return Err(ProviderError::GuestBridge(
            "rebuilding with this environment changed Podfile.lock; synchronize and run the test build again before a signed archive"
                .to_string(),
        ));
    }
    if !status.success() {
        return Err(ProviderError::GuestBridge(format!(
            "the web asset rebuild failed:\n{}",
            tail.join("\n")
        )));
    }

    Ok(())
}

pub(crate) fn apple_progress(
    phase: AppleProjectPhase,
    completed_bytes: u64,
    total_bytes: u64,
    started_at: Instant,
    detail: &str,
    log_line: Option<String>,
) -> AppleProjectProgress {
    AppleProjectProgress {
        phase,
        completed_bytes,
        total_bytes,
        elapsed_seconds: started_at.elapsed().as_secs(),
        detail: detail.to_string(),
        log_line,
    }
}

pub(crate) fn signing_progress(
    phase: SigningProvisioningPhase,
    completed_bytes: u64,
    total_bytes: u64,
    started_at: Instant,
    detail: &str,
) -> SigningProvisioningProgress {
    SigningProvisioningProgress {
        phase,
        completed_bytes,
        total_bytes,
        elapsed_seconds: started_at.elapsed().as_secs(),
        detail: detail.to_string(),
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "buildbridge-snapshot-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn macos_snapshot_uses_system_tar_without_host_metadata() {
        let root = Path::new("/Users/Build User/project");
        let archive = Path::new("/tmp/build snapshot.tar.gz");
        let command =
            workspace_archive_command(root, archive, true, &SnapshotExclusions::default());
        assert_eq!(command.get_program(), "/usr/bin/tar");
        let args = command.get_args().collect::<Vec<_>>();
        for flag in [
            "--no-mac-metadata",
            "--no-xattrs",
            "--no-acls",
            "--no-fflags",
        ] {
            assert!(args.contains(&std::ffi::OsStr::new(flag)));
        }
        assert!(args.contains(&archive.as_os_str()));
        assert_eq!(&args[args.len() - 3..], ["-C", root.to_str().unwrap(), "."]);
    }

    #[test]
    fn laranative_snapshots_keep_shell_assets_and_leave_generated_files_behind() {
        let fixture = Fixture::new();
        let root = fixture.0.join("project");
        let archive = fixture.0.join("project.tar.gz");
        let layout = ProjectLayout {
            kind: ProjectKind::LaraNative,
            ..ProjectLayout::capacitor_default()
        };
        let mut exclusions = SnapshotExclusions::for_layout(&layout);
        for file in [
            "native/dist/index.html",
            "dist/unused.js",
            "target/build-output",
            "native/gen/android/.tauri/cli-options-server.json",
            "native/gen/android/keystore.properties",
            "signing/upload.JKS",
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "fixture").unwrap();
        }
        assert_eq!(inspect_snapshot_tree(&root, &mut exclusions).unwrap().0, 1);
        assert!(
            workspace_archive_command(&root, &archive, cfg!(target_os = "macos"), &exclusions)
                .status()
                .unwrap()
                .success()
        );
        let listing = Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .output()
            .unwrap();
        assert!(listing.status.success());
        let paths = String::from_utf8(listing.stdout).unwrap();
        assert!(paths.contains("native/dist/index.html"), "{paths}");
        for excluded in [
            "unused.js",
            "build-output",
            "cli-options-server.json",
            "keystore.properties",
            "upload.JKS",
        ] {
            assert!(!paths.contains(excluded), "{paths}");
        }
    }

    #[test]
    fn source_archive_matches_secret_and_dependency_exclusions() {
        let fixture = Fixture::new();
        let root = fixture.0.join("project with spaces");
        let archive = fixture.0.join("source snapshot.tar.gz");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("android/app/build")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join("package.json"), "{}").unwrap();
        fs::write(root.join("src/app.ts"), "export const app = true").unwrap();
        let mut exclusions = SnapshotExclusions::for_layout(&ProjectLayout::capacitor_default());
        for secret in [
            ".env.production",
            ".npmrc",
            "id_ed25519",
            "signing.P8",
            "identity.p12",
            "identity.P12",
            "identity.pFx",
            "cert.PEM",
            "secret.Key",
            "app.MOBILEprovision",
            "android/local.properties",
            "android/app/build/output.apk",
            "node_modules/secret.js",
        ] {
            assert!(
                snapshot_path_excluded(Path::new(secret), &exclusions),
                "{secret}"
            );
            fs::write(root.join(secret), "excluded").unwrap();
        }
        // A Gradle module anywhere keeps its output behind; a folder merely called build stays.
        fs::create_dir_all(root.join("libs/shared/build/classes")).unwrap();
        fs::write(root.join("libs/shared/build.gradle.kts"), "plugins {}").unwrap();
        fs::write(root.join("libs/shared/build/classes/A.class"), "excluded").unwrap();
        fs::create_dir_all(root.join("scripts/build")).unwrap();
        fs::write(root.join("scripts/build/release.sh"), "kept").unwrap();
        assert_eq!(inspect_snapshot_tree(&root, &mut exclusions).unwrap().0, 4);
        create_workspace_archive(&root, &archive, &exclusions).unwrap();
        let output = Command::new("tar")
            .arg("-tzf")
            .arg(&archive)
            .tracked_output()
            .unwrap();
        assert!(output.status.success());
        let listing = String::from_utf8(output.stdout).unwrap();
        let mut files = listing
            .lines()
            .filter(|line| !line.ends_with('/'))
            .collect::<Vec<_>>();
        files.sort_unstable();
        assert_eq!(
            files,
            [
                "./libs/shared/build.gradle.kts",
                "./package.json",
                "./scripts/build/release.sh",
                "./src/app.ts"
            ]
        );
    }

    #[test]
    fn snapshot_checksum_uses_the_host_tool_and_returns_canonical_sha256() {
        let fixture = Fixture::new();
        let path = fixture.0.join("file with spaces.txt");
        fs::write(&path, "abc").unwrap();
        assert_eq!(
            snapshot_sha256(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn guest_operations_need_a_valid_username_an_unprivileged_port_and_both_pinned_files() {
        let fixture = Fixture::new();
        let identity = fixture.0.join("id_ed25519");
        let known_hosts = fixture.0.join("known_hosts");
        fs::write(&identity, "key").unwrap();
        fs::write(&known_hosts, "host").unwrap();
        assert!(validate_guest_operation(1024, "builder", &identity, &known_hosts).is_ok());
        assert!(validate_guest_operation(50922, "_svc.user-1", &identity, &known_hosts).is_ok());
        for (port, username) in [
            (1023, "builder"),
            (0, "builder"),
            (2222, ""),
            (2222, "root;id"),
            (2222, "1builder"),
            (2222, "builder user"),
        ] {
            assert!(
                validate_guest_operation(port, username, &identity, &known_hosts).is_err(),
                "{port} {username:?}"
            );
        }
        assert!(
            validate_guest_operation(2222, "builder", &fixture.0.join("missing"), &known_hosts)
                .is_err()
        );
        assert!(
            validate_guest_operation(2222, "builder", &identity, &fixture.0).is_err(),
            "a directory is not a known_hosts file"
        );
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_inspection_refuses_symbolic_links_outside_excluded_folders() {
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.0.join("src")).unwrap();
        fs::write(fixture.0.join("src/index.ts"), "export {}").unwrap();
        fs::write(fixture.0.join("package.json"), "{}").unwrap();
        fs::create_dir_all(fixture.0.join("node_modules/pkg")).unwrap();
        std::os::unix::fs::symlink("../../src", fixture.0.join("node_modules/pkg/link")).unwrap();
        let mut exclusions = SnapshotExclusions::default();
        assert_eq!(
            inspect_snapshot_tree(&fixture.0, &mut exclusions).unwrap(),
            (2, 11)
        );
        std::os::unix::fs::symlink("/etc/hostname", fixture.0.join("src/escape")).unwrap();
        let error = inspect_snapshot_tree(&fixture.0, &mut exclusions)
            .unwrap_err()
            .to_string();
        assert!(error.contains("symbolic link"), "{error}");
        assert!(error.contains("src/escape"), "{error}");
        assert!(!error.contains("/etc/hostname"), "{error}");
        assert!(!error.contains(fixture.0.to_str().unwrap()), "{error}");
    }
}
