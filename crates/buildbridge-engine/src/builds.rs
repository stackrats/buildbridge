//! Xcode import and activation, signing provisioning, workspace sync, and the builds.

use super::*;
pub async fn import_mac_xcode_package(
    app: &Engine,
    machine_id: String,
    input: ImportMacXcodeInput,
) -> Result<ImportMacXcodeResult, String> {
    let package_path = PathBuf::from(input.path.trim());
    if input.path.trim().is_empty() {
        return Err("Drop or enter the absolute path to an Xcode .xip package.".to_string());
    }

    let paths = MachinePaths::resolve(app, &machine_id)?;
    let profile = machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .clone();
    let access = load_mac_guest_access(&paths)?
        .ok_or_else(|| "Configure the macOS short username first.".to_string())?;
    let current = build_machine_view(app, &paths).await?;
    if current.runtime.state != ContainerState::Running {
        return Err("Start the macOS machine before importing Xcode.".to_string());
    }
    if current.guest.ssh.trust != GuestTrustState::Trusted
        || !current.guest.diagnostics.authenticated
    {
        return Err(
            "Trust the guest fingerprint and finish buildbridge key authentication first."
                .to_string(),
        );
    }
    if current.guest.diagnostics.xcode_selected {
        return Err("The guest already has an active Xcode toolchain.".to_string());
    }

    let identity_path = paths.guest_identity();
    let known_hosts_path = paths.known_hosts();
    let guard = begin_machine_operation(app, &machine_id, "importing_xcode")?;
    let event_app = app.clone();
    let event_machine_id = machine_id.clone();
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        buildbridge_machines::import_xcode_package(
            &package_path,
            profile.ssh_port,
            &access.username,
            &identity_path,
            &known_hosts_path,
            |progress: XcodeImportProgress| {
                emit_machine_progress(
                    &event_app,
                    XCODE_PROGRESS_EVENT,
                    &event_machine_id,
                    progress,
                );
            },
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    let imported = finish_operation(&cancel_probe, joined)?;
    let view = build_machine_view(app, &paths).await?;

    Ok(ImportMacXcodeResult {
        view,
        installed_path: imported.installed_path,
        activation_commands: imported.activation_commands,
    })
}
pub async fn activate_mac_xcode(
    app: &Engine,
    machine_id: String,
    input: ActivateMacXcodeInput,
) -> Result<MachineView, String> {
    let paths = MachinePaths::resolve(app, &machine_id)?;
    let profile = machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .clone();
    let access = load_mac_guest_access(&paths)?
        .ok_or_else(|| "Configure the macOS short username first.".to_string())?;
    let current = build_machine_view(app, &paths).await?;
    if current.runtime.state != ContainerState::Running {
        return Err("Start the macOS machine before activating Xcode.".to_string());
    }
    if current.guest.ssh.trust != GuestTrustState::Trusted
        || !current.guest.diagnostics.authenticated
    {
        return Err(
            "Trust the guest fingerprint and finish buildbridge key authentication first."
                .to_string(),
        );
    }
    if current.guest.diagnostics.xcode_selected {
        return Ok(current);
    }
    if current.guest.diagnostics.xcode_version.is_none() {
        return Err("Import and expand Xcode before activating it.".to_string());
    }

    let identity_path = paths.guest_identity();
    let known_hosts_path = paths.known_hosts();
    let guard = begin_machine_operation(app, &machine_id, "activating_xcode")?;
    let event_app = app.clone();
    let event_machine_id = machine_id.clone();
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let password = input.password.filter(|value| !value.is_empty());
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        let mut report = |progress: XcodeImportProgress| {
            emit_machine_progress(
                &event_app,
                XCODE_PROGRESS_EVENT,
                &event_machine_id,
                progress,
            );
        };
        match password {
            Some(password) => buildbridge_machines::activate_xcode_with_password(
                profile.ssh_port,
                &access.username,
                &identity_path,
                &known_hosts_path,
                &password,
                &mut report,
            ),
            None => buildbridge_machines::activate_xcode(
                profile.ssh_port,
                &access.username,
                &identity_path,
                &known_hosts_path,
                &mut report,
            ),
        }
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    finish_operation(&cancel_probe, joined)?;

    build_machine_view(app, &paths).await
}
pub async fn provision_mac_signing(
    app: &Engine,
    machine_id: String,
) -> Result<MachineView, String> {
    let secrets = resolve_signing_kit_for(app, &machine_id).await?;
    provision_with_kit(app, &machine_id, secrets).await
}

/// Provisions one kit into a machine's guest keychain: the distribution identity, the
/// development identity when the kit holds one, and the project's profiles, replacing what the
/// previous provisioning installed. A kit that holds a Team key but no distribution files gets
/// them created at Apple first, so a Team key and a keychain password are all a kit needs.
pub(crate) async fn provision_with_kit(
    app: &Engine,
    machine_id: &str,
    mut secrets: StoredSigningKit,
) -> Result<MachineView, String> {
    let paths = MachinePaths::resolve(app, machine_id)?;
    let profile = machines::load_registry(app)?
        .find(machine_id)?
        .config
        .clone();
    let access = load_mac_guest_access(&paths)?
        .ok_or_else(|| "Configure the macOS short username first.".to_string())?;
    let workspace = load_apple_workspace(&paths)?
        .ok_or_else(|| "Approve and verify an Apple project first.".to_string())?;
    if !workspace.last_build_succeeded {
        return Err(
            "Complete the unsigned project test build before provisioning signing.".to_string(),
        );
    }
    let development_team = workspace
        .development_team
        .clone()
        .ok_or_else(|| undetected_development_team(&workspace.layout))?;
    let bundle_identifier = workspace
        .bundle_identifier
        .clone()
        .ok_or_else(|| undetected_bundle_identifier(&workspace.layout))?;
    let current = build_machine_view(app, &paths).await?;
    ensure_apple_project_guest_ready(&current)?;
    let container_id = current
        .runtime
        .container_id
        .clone()
        .ok_or_else(|| "The running macOS container identity is unavailable.".to_string())?;
    let previous_profile_uuids = current
        .signing
        .as_ref()
        .map(|signing| {
            signing
                .profiles
                .iter()
                .map(|profile| profile.uuid.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let guard = begin_machine_operation(app, machine_id, "provisioning_signing")?;
    if !kit_has_distribution_set(&secrets) && kit_has_team_key(&secrets) {
        let started = std::time::Instant::now();
        let report = |phase: buildbridge_machines::SigningProvisioningPhase, detail: &str| {
            emit_machine_progress(
                app,
                SIGNING_PROGRESS_EVENT,
                machine_id,
                SigningProvisioningProgress {
                    phase,
                    completed_bytes: 0,
                    total_bytes: 0,
                    elapsed_seconds: started.elapsed().as_secs(),
                    detail: detail.to_string(),
                },
            );
        };
        ensure_distribution_set(
            app,
            &mut secrets,
            &bundle_identifier,
            &workspace.name,
            &report,
        )
        .await?;
    }

    let distribution_certificate = match (
        secrets.signing_certificate_path,
        secrets.signing_certificate_password,
    ) {
        (Some(path), Some(password)) => Some((
            PathBuf::from(ensure_macos_importable_pkcs12(&path, &password)?),
            password,
        )),
        (Some(_), None) => {
            return Err(
                "Store the certificate passphrase in the operating-system vault first.".to_string(),
            );
        }
        (None, _) => None,
    };
    let development_certificate = match (
        secrets.development_certificate_path,
        secrets.development_certificate_password,
    ) {
        (Some(path), Some(password)) => Some((
            PathBuf::from(ensure_macos_importable_pkcs12(&path, &password)?),
            password,
        )),
        (Some(_), None) => {
            return Err(
                "Store the development certificate passphrase in the operating-system vault first."
                    .to_string(),
            );
        }
        (None, _) => None,
    };
    if distribution_certificate.is_none() && development_certificate.is_none() {
        return Err(
            "These credentials hold no signing identity. Store a distribution identity with its App Store profile, or a development identity for phone builds, first."
                .to_string(),
        );
    }
    let profile_paths = secrets
        .provisioning_profile_paths
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    if distribution_certificate.is_some() && profile_paths.is_empty() {
        return Err("Choose at least one .mobileprovision profile first.".to_string());
    }
    let keychain_password = secrets.guest_keychain_password.ok_or_else(|| {
        "Store a dedicated guest keychain password in the operating-system vault first.".to_string()
    })?;
    let extra_bundle_identifiers: Vec<String> = workspace
        .debug_bundle_identifier
        .iter()
        .filter(|debug| *debug != &bundle_identifier)
        .cloned()
        .collect();
    let identity_path = paths.guest_identity();
    let known_hosts_path = paths.known_hosts();

    if current.signing.is_some()
        && let Err(error) = remove_signing_provisioning_record(&paths)
    {
        drop(guard);
        return Err(error);
    }

    let event_app = app.clone();
    let event_machine_id = machine_id.to_string();
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        if !previous_profile_uuids.is_empty() {
            buildbridge_machines::clear_signing(
                &previous_profile_uuids,
                profile.ssh_port,
                &access.username,
                &identity_path,
                &known_hosts_path,
            )
            .map_err(|error| error.to_string())?;
        }
        let material = buildbridge_machines::SigningMaterial {
            distribution_certificate: distribution_certificate
                .as_ref()
                .map(|(path, password)| (path.as_path(), password.as_str())),
            development_certificate: development_certificate
                .as_ref()
                .map(|(path, password)| (path.as_path(), password.as_str())),
            profile_paths: &profile_paths,
            keychain_password: &keychain_password,
            extra_bundle_identifiers: &extra_bundle_identifiers,
        };
        buildbridge_machines::provision_signing(
            &material,
            &development_team,
            &bundle_identifier,
            profile.ssh_port,
            &access.username,
            &identity_path,
            &known_hosts_path,
            |progress: SigningProvisioningProgress| {
                emit_machine_progress(
                    &event_app,
                    SIGNING_PROGRESS_EVENT,
                    &event_machine_id,
                    progress,
                );
            },
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    let result = finish_operation(&cancel_probe, joined)?;
    save_signing_provisioning(
        &paths,
        &StoredSigningProvisioning {
            container_id,
            result,
        },
    )?;

    build_machine_view(app, &paths).await
}
pub async fn clear_mac_guest_signing(
    app: &Engine,
    machine_id: String,
) -> Result<MachineView, String> {
    let guest = guest_context(app, &machine_id).await?;
    let paths = guest.paths.clone();
    let profile_uuids = guest
        .current
        .signing
        .as_ref()
        .ok_or_else(|| "No provisioned signing state is recorded for this guest.".to_string())?
        .profiles
        .iter()
        .map(|profile| profile.uuid.clone())
        .collect::<Vec<_>>();
    run_machine_operation(app, &machine_id, "clearing_signing", move || {
        buildbridge_machines::clear_signing(
            &profile_uuids,
            guest.ssh_port(),
            &guest.username,
            &guest.identity_path,
            &guest.known_hosts_path,
        )
        .map_err(|error| error.to_string())
    })
    .await?;
    remove_signing_provisioning_record(&paths)?;

    build_machine_view(app, &paths).await
}
pub async fn approve_apple_workspace(
    app: &Engine,
    machine_id: String,
    input: ApproveAppleWorkspaceInput,
) -> Result<MachineView, String> {
    let paths = MachinePaths::resolve(app, &machine_id)?;
    if !machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .provider
        .is_macos()
    {
        return Err(
            "This is an Android machine; approve the project as an Android project.".to_string(),
        );
    }
    let approved = inspect_apple_workspace(
        input.path.trim(),
        input.scheme.as_deref(),
        input.native_only,
    )?;
    let workspace = match load_apple_workspace(&paths)? {
        Some(existing) if existing.local_path == approved.local_path => StoredAppleWorkspace {
            name: approved.name,
            layout: approved.layout,
            scheme: approved.scheme,
            development_team: approved.development_team,
            bundle_identifier: approved.bundle_identifier,
            ..existing
        },
        _ => approved,
    };
    save_apple_workspace(&paths, &workspace)?;

    build_machine_view(app, &paths).await
}
pub async fn clear_apple_workspace(
    app: &Engine,
    machine_id: String,
) -> Result<MachineView, String> {
    let paths = MachinePaths::resolve(app, &machine_id)?;
    remove_file_if_present(&paths.apple_workspace())?;

    build_machine_view(app, &paths).await
}
pub async fn sync_apple_workspace(
    app: &Engine,
    machine_id: String,
) -> Result<SyncAppleWorkspaceResult, String> {
    sync_apple_workspace_from(app, &machine_id, None).await
}

/// Synchronizes a source tree into the guest: the approved folder as it is, or a checked-out
/// revision of the same project when a remote build names a ref.
pub(crate) async fn sync_apple_workspace_from(
    app: &Engine,
    machine_id: &str,
    source: Option<(PathBuf, WorkspaceSource)>,
) -> Result<SyncAppleWorkspaceResult, String> {
    sync_apple_workspace_with_env(app, machine_id, source, None).await
}

pub(crate) async fn sync_apple_workspace_with_env(
    app: &Engine,
    machine_id: &str,
    source: Option<(PathBuf, WorkspaceSource)>,
    env_override: Option<Option<String>>,
) -> Result<SyncAppleWorkspaceResult, String> {
    let paths = MachinePaths::resolve(app, machine_id)?;
    let profile = machines::load_registry(app)?
        .find(machine_id)?
        .config
        .clone();
    let access = load_mac_guest_access(&paths)?
        .ok_or_else(|| "Configure the macOS short username first.".to_string())?;
    let mut workspace = load_apple_workspace(&paths)?
        .ok_or_else(|| "Approve a local Apple project first.".to_string())?;
    let current = build_machine_view(app, &paths).await?;
    ensure_apple_project_guest_ready(&current)?;
    let identity_path = paths.guest_identity();
    let known_hosts_path = paths.known_hosts();
    let (workspace_path, source) = source.unwrap_or_else(|| {
        (
            PathBuf::from(&workspace.local_path),
            WorkspaceSource::folder(),
        )
    });
    let env_files = match env_override {
        Some(id) => guest_env_files_for_set(id.as_deref())
            .await?
            .map(|(_, files)| files),
        None => guest_env_files_for(app, machine_id).await?,
    };
    let guard = begin_machine_operation(app, machine_id, "synchronizing")?;

    let event_app = app.clone();
    let event_machine_id = machine_id.to_string();
    let layout = workspace.layout.clone();
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        let project_env = buildbridge_machines::laranative_phone_env(&workspace_path, &layout);
        buildbridge_machines::sync_apple_workspace(
            &workspace_path,
            &layout,
            env_files.as_ref(),
            project_env.as_deref(),
            profile.ssh_port,
            &access.username,
            &identity_path,
            &known_hosts_path,
            |progress: AppleProjectProgress| {
                emit_machine_progress(
                    &event_app,
                    PROJECT_PROGRESS_EVENT,
                    &event_machine_id,
                    progress,
                );
            },
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    let sync = finish_operation(&cancel_probe, joined)?;

    workspace.last_snapshot_sha256 = Some(sync.snapshot_sha256.clone());
    workspace.last_sync_file_count = Some(sync.source_file_count);
    workspace.last_sync_bytes = Some(sync.source_bytes);
    workspace.last_synced_at_epoch_seconds = Some(crate::machines::now_epoch_seconds());
    invalidate_apple_build(&mut workspace);
    workspace.last_source = Some(source);
    save_apple_workspace(&paths, &workspace)?;
    let view = build_machine_view(app, &paths).await?;

    Ok(SyncAppleWorkspaceResult { view, sync })
}

/// A new snapshot or framework preparation can change the Debug build settings, so its
/// resolved identity expires along with the previous unsigned build's result.
fn invalidate_apple_build(workspace: &mut StoredAppleWorkspace) {
    workspace.last_build_succeeded = false;
    workspace.last_xcode_version = None;
    workspace.last_native_lock_updated = false;
    workspace.last_build_target = None;
    workspace.debug_bundle_identifier = None;
}

pub async fn run_apple_smoke_build(
    app: &Engine,
    machine_id: String,
    input: Option<RunAppleSmokeBuildInput>,
) -> Result<RunAppleSmokeBuildResult, String> {
    let RunAppleSmokeBuildInput { target, version } = input.unwrap_or_default();
    let paths = MachinePaths::resolve(app, &machine_id)?;
    let profile = machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .clone();
    let access = load_mac_guest_access(&paths)?
        .ok_or_else(|| "Configure the macOS short username first.".to_string())?;
    let mut workspace = load_apple_workspace(&paths)?
        .ok_or_else(|| "Approve and synchronize a local Apple project first.".to_string())?;
    if workspace.last_snapshot_sha256.is_none() {
        return Err("Synchronize the approved project before running a test build.".to_string());
    }
    let requested_version =
        resolve_apple_project_version(&workspace.local_path, &workspace.layout, version)?;
    let current = build_machine_view(app, &paths).await?;
    ensure_apple_project_guest_ready(&current)?;
    let identity_path = paths.guest_identity();
    let known_hosts_path = paths.known_hosts();
    let guard = begin_machine_operation(app, &machine_id, "test_building")?;
    // The project takes the version before the build does, so it is never behind an app.
    if let Some(version) = &requested_version
        && let Err(error) =
            write_apple_project_version(&workspace.local_path, &workspace.layout, version)
    {
        drop(guard);
        return Err(error);
    }
    invalidate_apple_build(&mut workspace);
    if let Err(error) = save_apple_workspace(&paths, &workspace) {
        drop(guard);
        return Err(error);
    }

    let event_app = app.clone();
    let event_machine_id = machine_id.clone();
    let layout = workspace.layout.clone();
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        buildbridge_machines::run_apple_smoke_build(
            profile.ssh_port,
            &access.username,
            &identity_path,
            &known_hosts_path,
            &layout,
            target,
            requested_version.as_ref(),
            |progress: AppleProjectProgress| {
                emit_machine_progress(
                    &event_app,
                    PROJECT_PROGRESS_EVENT,
                    &event_machine_id,
                    progress,
                );
            },
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    let build = finish_operation(&cancel_probe, joined)?;

    workspace.last_build_succeeded = true;
    workspace.last_xcode_version = Some(build.xcode_version.clone());
    workspace.last_native_lock_updated = build.native_lockfile_updated;
    workspace.last_build_target = Some(build.target);
    save_apple_workspace(&paths, &workspace)?;
    let view = build_machine_view(app, &paths).await?;

    Ok(RunAppleSmokeBuildResult { view, build })
}
/// The signed archive. A requested version is written into the project on the host and
/// applied inside the guest for this archive, so the project and the IPA say the same thing
/// without a new sync; with none, the archive carries the version the synced project has.
pub async fn run_apple_signed_archive(
    app: &Engine,
    machine_id: String,
    env_set_id: Option<String>,
    version: Option<ProjectVersionInput>,
) -> Result<RunAppleArchiveResult, String> {
    let paths = MachinePaths::resolve(app, &machine_id)?;
    remove_apple_archive_error(&paths)?;
    // The env is a per-build choice: it rebuilds the web assets inside the guest before the
    // archive, so the synced source and the test build are not repeated.
    let chosen_env = guest_env_files_for_set(env_set_id.as_deref()).await?;
    let profile = machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .clone();
    let access = load_mac_guest_access(&paths)?
        .ok_or_else(|| "Configure the macOS short username first.".to_string())?;
    let workspace = load_apple_workspace(&paths)?
        .ok_or_else(|| "Approve and synchronize a local Apple project first.".to_string())?;
    if !workspace.last_build_succeeded || workspace.last_snapshot_sha256.is_none() {
        return Err("Complete the unsigned project test build first.".to_string());
    }
    if workspace.last_native_lock_updated {
        return Err(
            "The guest updated Podfile.lock. Synchronize an approved host lock before creating a signed Release archive."
                .to_string(),
        );
    }
    let requested_version =
        resolve_apple_project_version(&workspace.local_path, &workspace.layout, version)?;
    let current = build_machine_view(app, &paths).await?;
    ensure_apple_project_guest_ready(&current)?;
    let signing = current
        .signing
        .clone()
        .ok_or_else(|| "Provision and verify signing in macOS first.".to_string())?;
    let distribution = signing.distribution_identity.clone().ok_or_else(|| {
        "The provisioned credentials hold only a development identity. A signed archive needs a distribution identity and an App Store profile; add them to the credentials and provision again."
            .to_string()
    })?;
    if workspace.development_team.as_deref() != Some(&signing.development_team)
        || workspace.bundle_identifier.as_deref() != Some(&signing.bundle_identifier)
    {
        return Err(
            "The provisioned signing identity no longer matches the approved project.".to_string(),
        );
    }
    let secrets = resolve_signing_kit_for(app, &machine_id).await?;
    let keychain_password = secrets.guest_keychain_password.ok_or_else(|| {
        "The signing keychain credential is missing from the OS vault.".to_string()
    })?;
    let container_id = current
        .runtime
        .container_id
        .clone()
        .ok_or_else(|| "The macOS builder container identity is unavailable.".to_string())?;
    let snapshot_sha256 = workspace
        .last_snapshot_sha256
        .clone()
        .expect("checked above");
    let output_directory = prepare_apple_archive_output_dir(&paths)?;
    let identity_path = paths.guest_identity();
    let known_hosts_path = paths.known_hosts();
    let signing_certificate_sha256 = distribution.certificate_sha256;
    let guard = match begin_machine_operation(app, &machine_id, "archiving") {
        Ok(guard) => guard,
        Err(error) => {
            let _ = fs::remove_dir(&output_directory);
            return Err(error);
        }
    };
    // The project takes the version before the archive does, so it is never behind an IPA.
    if let Some(version) = &requested_version
        && let Err(error) =
            write_apple_project_version(&workspace.local_path, &workspace.layout, version)
    {
        drop(guard);
        let _ = fs::remove_dir(&output_directory);
        return Err(error);
    }

    let event_app = app.clone();
    let event_machine_id = machine_id.clone();
    let operation_output_directory = output_directory.clone();
    let layout = workspace.layout.clone();
    let local_path = workspace.local_path.clone();
    let env_set_name = chosen_env.as_ref().map(|(name, _)| name.clone());
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        let started_at = std::time::Instant::now();
        let mut archive = buildbridge_machines::run_signed_apple_archive(
            profile.ssh_port,
            &access.username,
            &identity_path,
            &known_hosts_path,
            &signing,
            &layout,
            &keychain_password,
            chosen_env.as_ref().map(|(_, files)| files),
            requested_version.as_ref(),
            &operation_output_directory,
            |progress: AppleArchiveProgress| {
                emit_machine_progress(
                    &event_app,
                    ARCHIVE_PROGRESS_EVENT,
                    &event_machine_id,
                    progress,
                );
            },
        )
        .map_err(|error| error.to_string())?;
        if layout.kind == ProjectKind::LaraNative {
            let note = record_laranative_updates(
                &local_path,
                buildbridge_machines::apple_laranative_updates(
                    profile.ssh_port,
                    &access.username,
                    &identity_path,
                    &known_hosts_path,
                ),
                &ProjectVersion {
                    version: archive.marketing_version.clone(),
                    build: archive.build_number.clone(),
                },
                false,
            );
            if let Some(note) = note {
                emit_machine_progress(
                    &event_app,
                    ARCHIVE_PROGRESS_EVENT,
                    &event_machine_id,
                    AppleArchiveProgress {
                        phase: AppleArchivePhase::Completed,
                        completed_bytes: 0,
                        total_bytes: 0,
                        elapsed_seconds: started_at.elapsed().as_secs(),
                        detail: "The archive is ready.".to_string(),
                        log_line: Some(note.clone()),
                    },
                );
                archive.output_tail.push(note);
            }
        }
        Ok(archive)
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    let archive = match finish_operation(&cancel_probe, joined) {
        Ok(archive) => archive,
        Err(error) => {
            let _ = fs::remove_dir_all(&output_directory);
            if error != CANCELLED_MESSAGE {
                let _ = save_apple_archive_error(&paths, &error);
            }
            return Err(error);
        }
    };
    if let Err(error) = save_apple_archive(
        &paths,
        &StoredAppleArchive {
            container_id,
            snapshot_sha256,
            signing_certificate_sha256,
            result: archive.clone(),
            env_set_name,
        },
    ) {
        let _ = fs::remove_dir_all(&output_directory);
        let _ = save_apple_archive_error(&paths, &error);
        return Err(error);
    }
    remove_apple_archive_error(&paths)?;
    let view = build_machine_view(app, &paths).await?;

    Ok(RunAppleArchiveResult { view, archive })
}
pub async fn reveal_apple_archive(app: &Engine, machine_id: String) -> Result<(), String> {
    let paths = MachinePaths::resolve(app, &machine_id)?;
    let stored = load_apple_archive(&paths)?
        .ok_or_else(|| "No retained signed archive is available.".to_string())?;
    let directory = validated_apple_archive_directory(&paths, &stored.result)?;
    reveal_directory(&directory, "the signed artifacts").await
}
pub async fn clear_apple_archive(app: &Engine, machine_id: String) -> Result<MachineView, String> {
    let paths = MachinePaths::resolve(app, &machine_id)?;
    let guard = begin_machine_operation(app, &machine_id, "clearing_archive")?;
    if let Some(stored) = load_apple_archive(&paths)? {
        let directory = validated_apple_archive_directory(&paths, &stored.result)?;
        fs::remove_dir_all(directory)
            .map_err(|error| format!("Could not remove the signed artifacts: {error}"))?;
    }
    remove_apple_archive_record(&paths)?;
    remove_apple_archive_error(&paths)?;

    drop(guard);
    build_machine_view(app, &paths).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synchronizing_or_preparing_a_build_invalidates_the_resolved_debug_identity() {
        let mut workspace: StoredAppleWorkspace = serde_json::from_value(serde_json::json!({
            "localPath": "/unused-project",
            "name": "Example",
            "scheme": "App",
            "developmentTeam": "TEAM123456",
            "bundleIdentifier": "com.example.app",
            "debugBundleIdentifier": "com.example.app.old-debug",
            "lastSnapshotSha256": "current-snapshot",
            "lastBuildSucceeded": true,
            "lastXcodeVersion": "Xcode 26",
            "lastNativeLockUpdated": true,
            "lastBuildTarget": "device_sdk"
        }))
        .unwrap();

        invalidate_apple_build(&mut workspace);

        assert!(workspace.debug_bundle_identifier.is_none());
        assert!(!workspace.last_build_succeeded);
        assert!(workspace.last_xcode_version.is_none());
        assert!(!workspace.last_native_lock_updated);
        assert!(workspace.last_build_target.is_none());
        assert_eq!(
            workspace.bundle_identifier.as_deref(),
            Some("com.example.app")
        );
        assert_eq!(
            workspace.last_snapshot_sha256.as_deref(),
            Some("current-snapshot")
        );
    }
}
