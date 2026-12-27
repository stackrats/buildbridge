//! The views the desktop renders: one machine, and the list of machines.

use super::*;

pub(crate) fn is_live(state: ContainerState) -> bool {
    matches!(
        state,
        ContainerState::Running | ContainerState::Paused | ContainerState::Restarting
    )
}

pub(crate) fn ensure_apple_project_guest_ready(view: &MachineView) -> Result<(), String> {
    if view.runtime.state != ContainerState::Running {
        return Err("Start the macOS machine first.".to_string());
    }
    if view.guest.ssh.trust != GuestTrustState::Trusted || !view.guest.diagnostics.authenticated {
        return Err("Finish the pinned macOS guest connection first.".to_string());
    }
    if !view.guest.diagnostics.xcode_selected {
        return Err("Activate Xcode before preparing an Apple project.".to_string());
    }

    Ok(())
}

/// What an Android machine needs before a build touches it: a running container.
pub(crate) fn ensure_android_container_ready(view: &MachineView) -> Result<(), String> {
    if !view.profile.provider.is_macos() && view.android.is_none() {
        return Err("This machine is not an Android machine.".to_string());
    }
    if view.runtime.state != ContainerState::Running {
        return Err("Start the Android toolchain first.".to_string());
    }

    Ok(())
}

pub(crate) async fn build_machine_list_view(app: &Engine) -> Result<MachineListView, String> {
    let registry = machines::load_registry(app)?;
    let mut entries = Vec::with_capacity(registry.machines.len());
    for machine in &registry.machines {
        let paths = MachinePaths::resolve(app, &machine.id)?;
        let workspace_name = if machine.config.provider.is_macos() {
            load_apple_workspace(&paths)?.map(|workspace| workspace.name)
        } else {
            load_android_workspace(&paths)?.map(|workspace| workspace.name)
        };
        let signing = load_signing_provisioning(&paths)?;
        entries.push((machine.clone(), paths, workspace_name, signing));
    }
    let busy = app
        .state()
        .busy_machines
        .lock()
        .map_err(|_| "The machine operation registry is poisoned.".to_string())?
        .clone();
    let template_app = app.clone();
    let (host, machines) = tokio::task::spawn_blocking(move || {
        let host = buildbridge_machines::probe_host();
        let mut summaries = Vec::with_capacity(entries.len());
        for (machine, paths, workspace_name, signing) in entries {
            let runtime =
                buildbridge_machines::status_for(&paths.container_name, machine.config.provider)
                    .map_err(|error| error.to_string())?;
            // Signing belongs to the container it was imported into; a rebuilt container drops it.
            let signing = signing
                .filter(|stored| runtime.container_id.as_deref() == Some(&stored.container_id));
            let macos = machine.config.provider.is_macos();
            summaries.push(MachineSummary {
                id: machine.id.clone(),
                platform: machine.config.provider.platform(),
                template_name: machine
                    .template_id
                    .as_deref()
                    .and_then(|id| template_name(&template_app, id)),
                config: machine.config,
                created_at_epoch_seconds: machine.created_at_epoch_seconds,
                state: runtime.state,
                container_id: runtime.container_id,
                busy_operation: busy.get(&machine.id).map(|label| (*label).to_string()),
                guest_configured: paths.guest_access().is_file(),
                trust_pinned: paths.known_hosts().is_file(),
                workspace_name,
                signing_kit_name: None,
                signing_provisioned: signing.is_some(),
                signing_identity: signing.and_then(|stored| {
                    let result = stored.result;
                    result
                        .distribution_identity
                        .or(result.development_identity)
                        .map(|identity| identity.identity_name)
                }),
                archive_retained: if macos {
                    paths.apple_archive_record().is_file()
                } else {
                    paths.android_release_record().is_file()
                },
                env_set_name: None,
                usb_ready: macos
                    && buildbridge_machines::inspect_container_layout(&paths.container_name)
                        .ok()
                        .flatten()
                        .is_some_and(|layout| {
                            layout.disk_on_host && layout.usb_access && layout.control_socket
                        }),
                device_run_retained: paths.apple_device_run_record().is_file()
                    || paths.android_device_run_record().is_file(),
            });
        }

        Ok::<_, String>((host, summaries))
    })
    .await
    .map_err(|error| error.to_string())??;

    // Kit and env-set names come from the vault, which the blocking probe above must not touch.
    let kits = read_signing_kits().await?.kits;
    let env_sets = read_env_sets()
        .await
        .map(|stored| stored.sets)
        .unwrap_or_default();
    let attachments = machines::load_registry(app)?;
    let mut machines = machines;
    for summary in &mut machines {
        let attached = attachments
            .find(&summary.id)
            .ok()
            .and_then(|machine| machine.signing_kit_id.clone());
        // The same rule as the machine view: nothing is attached on a machine's behalf, not
        // even when the host holds exactly one kit, so the row and the page never disagree.
        let kit = resolve_signing_kit(&kits, attached.as_deref());
        summary.signing_kit_name = kit.map(|kit| kit.name.clone());
        // An Android machine provisions nothing: its upload key is streamed in per release,
        // so "provisioned" is the attached kit holding one.
        if summary.platform == MachinePlatform::Android {
            summary.signing_provisioned = kit.is_some_and(kit_has_android_signing);
        }
        summary.env_set_name = attachments
            .find(&summary.id)
            .ok()
            .and_then(|machine| machine.env_set_id.as_deref())
            .and_then(|id| env_sets.iter().find(|set| set.id == id))
            .map(|set| set.name.clone());
    }

    Ok(MachineListView { host, machines })
}

pub(crate) async fn build_machine_view(
    app: &Engine,
    paths: &MachinePaths,
) -> Result<MachineView, String> {
    let profile = machines::load_registry(app)?
        .find(&paths.id)?
        .config
        .clone();
    let guest_access = load_mac_guest_access(paths)?;
    let busy_operation = busy_operation(app, &paths.id)?;
    let probe_paths = paths.clone();
    let probe_profile = profile.clone();
    let cached_devices = app
        .state()
        .guest_devices
        .lock()
        .ok()
        .and_then(|devices| devices.get(&paths.id).cloned())
        .unwrap_or_default();
    let (runtime, logs, guest, mut usb) = tokio::task::spawn_blocking(move || {
        let runtime =
            buildbridge_machines::status_for(&probe_paths.container_name, probe_profile.provider)
                .map_err(|error| error.to_string())?;
        let logs = buildbridge_machines::recent_logs(&probe_paths.container_name)
            .map_err(|error| error.to_string())?;
        // A toolchain container has no guest to probe and no phone to hand over.
        if !probe_profile.provider.is_macos() {
            return Ok::<_, String>((
                runtime,
                logs,
                MacGuestAccessView::default(),
                buildbridge_machines::MachineUsbStatus::not_applicable(),
            ));
        }
        let guest = build_mac_guest_view(
            &probe_profile,
            &runtime,
            guest_access.as_ref(),
            &probe_paths,
            cached_devices,
        )?;
        let usb = buildbridge_machines::machine_usb_status(
            &probe_paths.container_name,
            &probe_paths.qmp_endpoint(probe_profile.provider),
            runtime.state,
        );

        Ok::<_, String>((runtime, logs, guest, usb))
    })
    .await
    .map_err(|error| error.to_string())??;
    // The attach reports why the guest has not enumerated the phone; the probe cannot, so the
    // last reason is carried until the phone shows up or is detached.
    if let Some(attached) = usb.attached.as_mut() {
        let remembered = app
            .state()
            .usb_attach_issues
            .lock()
            .ok()
            .and_then(|issues| issues.get(&paths.id).cloned());
        if attached.enumerated {
            clear_usb_attach_issue(app, &paths.id);
        } else {
            attached.issue = remembered;
        }
    }
    let attached = attached_kit_id(app, &paths.id)?;
    let (kits, vault_issue) = match read_signing_kits().await {
        Ok(stored) => (stored.kits, None),
        Err(issue) => (Vec::new(), Some(issue)),
    };
    let resolved = resolve_signing_kit(&kits, attached.as_deref());
    let signing_kit = resolved.map(summarize_signing_kit);
    let env_set = match attached_env_set_id(app, &paths.id)? {
        Some(id) => read_env_sets()
            .await
            .ok()
            .and_then(|stored| stored.sets.into_iter().find(|set| set.id == id))
            .map(|set| summarize_env_set(&set, &[])),
        None => None,
    };
    let apple_workspace = load_apple_workspace(paths)?;
    let signing = load_signing_provisioning(paths)?
        .filter(|stored| runtime.container_id.as_deref() == Some(&stored.container_id))
        .map(|stored| stored.result);
    let (archive, archive_env_set) = load_apple_archive(paths)?
        .filter(|stored| {
            std::path::Path::new(&stored.result.ipa.path).is_file()
                && std::path::Path::new(&stored.result.archive.path).is_file()
        })
        .map(|stored| (Some(stored.result), stored.env_set_name))
        .unwrap_or((None, None));
    let archive_error = read_optional_text(&paths.apple_archive_error())?;
    let device_run = load_apple_device_run(paths)?
        .filter(|stored| runtime.container_id.as_deref() == Some(&stored.container_id))
        .map(|stored| stored.result);
    let device_run_error = read_optional_text(&paths.apple_device_run_error())?;
    let android = if profile.provider.is_macos() {
        None
    } else {
        let (release, release_env_set) = load_android_release(paths)?
            .filter(|stored| validated_android_release_directory(paths, &stored.result).is_ok())
            .map(|stored| (Some(stored.result), stored.env_set_name))
            .unwrap_or((None, None));
        Some(AndroidMachineView {
            workspace: load_android_workspace(paths)?,
            release,
            release_env_set,
            release_error: read_optional_text(&paths.android_release_error())?,
            device_run: load_android_device_run(paths)?,
            device_run_error: read_optional_text(&paths.android_device_run_error())?,
        })
    };
    let signing_health = signing_health_for(
        profile.provider.platform(),
        vault_issue.as_deref(),
        resolved,
        signing.is_some(),
    );
    let version_file = if profile.provider.is_macos() {
        apple_workspace.as_ref().map(|workspace| {
            let file = apple_version_file(&workspace.local_path, &workspace.layout);
            (&workspace.local_path, file)
        })
    } else {
        android
            .as_ref()
            .and_then(|android| android.workspace.as_ref())
            .map(|workspace| {
                let file = android_version_file(&workspace.local_path, &workspace.layout);
                (&workspace.local_path, file)
            })
    };
    let project_version = version_file
        .as_ref()
        .and_then(|(local_path, file)| read_project_version(local_path, file));
    let project_version_file = version_file.map(|(_, file)| file.relative().to_string());

    Ok(MachineView {
        machine_id: paths.id.clone(),
        template: template_ref_for(app, &paths.id),
        display_url: profile.display_url(),
        profile,
        busy_operation,
        runtime,
        signing_kit,
        env_set,
        signing_health,
        vault_issue,
        guest,
        apple_workspace,
        project_version,
        project_version_file,
        signing,
        archive,
        archive_env_set,
        archive_error,
        logs,
        usb,
        device_run,
        device_run_error,
        android,
    })
}

pub(crate) fn build_mac_guest_view(
    profile: &MachineConfig,
    runtime: &RuntimeStatus,
    access: Option<&StoredMacGuestAccess>,
    paths: &MachinePaths,
    devices: Vec<buildbridge_machines::GuestDevice>,
) -> Result<MacGuestAccessView, String> {
    let username = access.map(|value| value.username.clone());
    let public_key = read_optional_text(&paths.guest_public_key())?;

    if runtime.state != ContainerState::Running {
        return Ok(MacGuestAccessView {
            username,
            public_key,
            ssh: GuestSshStatus {
                issue: Some("Start the macOS machine to probe guest SSH.".to_string()),
                ..GuestSshStatus::default()
            },
            diagnostics: GuestDiagnostics::default(),
            devices: Vec::new(),
        });
    }

    let known_hosts_path = paths.known_hosts();
    let pinned_host_key = read_optional_text(&known_hosts_path)?;
    let ssh = buildbridge_machines::guest_ssh_status(profile.ssh_port, pinned_host_key.as_deref());
    let diagnostics = if ssh.trust == GuestTrustState::Trusted {
        match access {
            Some(access) => buildbridge_machines::guest_diagnostics(
                profile.ssh_port,
                &access.username,
                &paths.guest_identity(),
                &known_hosts_path,
            ),
            None => GuestDiagnostics {
                issue: Some("Enter the macOS short username to configure key access.".to_string()),
                ..GuestDiagnostics::default()
            },
        }
    } else {
        GuestDiagnostics::default()
    };

    Ok(MacGuestAccessView {
        username,
        public_key,
        ssh,
        diagnostics,
        devices,
    })
}

/// What saving a profile has to do to the container a machine already has.
pub(crate) enum ProfileChange {
    /// Nothing the container was created with moved, so it stays exactly as it is.
    KeepContainer,
    /// Memory, cores and the SSH port reach a machine only through the argv its container was
    /// created with, so the stopped container is removed and the next start creates it again
    /// from the saved profile. Everything the machine keeps is bound from this host — the
    /// macOS disk and its NVRAM, a toolchain's home with the SDK, the caches and the
    /// synchronized project — and none of it goes with the container.
    RecreateContainer,
}

/// Whether this profile may replace the stored one, and what that costs the container. The
/// name is free to change at any time; the hardware is fixed only while the machine runs.
pub(crate) async fn ensure_machine_profile_can_change(
    paths: &MachinePaths,
    stored: &MachineConfig,
    profile: &MachineConfig,
) -> Result<ProfileChange, String> {
    if stored.provider != profile.provider {
        return Err(
            "The provider is fixed when a machine is created; make a new machine to try another one."
                .to_string(),
        );
    }
    let unchanged_hardware = stored.macos_release == profile.macos_release
        && stored.memory_gib == profile.memory_gib
        && stored.cpu_cores == profile.cpu_cores
        && stored.ssh_port == profile.ssh_port;
    if unchanged_hardware {
        return Ok(ProfileChange::KeepContainer);
    }

    let provider = stored.provider;
    // The release names the macOS that is on the disk, not one that could be installed over
    // it: a container recreated for another release still boots the disk that is already
    // there. The choice closes as soon as that installation exists, whether or not a
    // container does.
    if provider.is_macos() && stored.macos_release != profile.macos_release {
        let disk = buildbridge_machines::MachineDisk::for_machine(stored, &paths.disk_dir(), None)
            .map_err(|error| error.to_string())?;
        if disk.ready() {
            return Err(
                "This machine has already installed macOS; the installer is only a choice while its disk is empty. Discard the container to install a different release, which deletes that disk."
                    .to_string(),
            );
        }
    }

    let container_name = paths.container_name.clone();
    let runtime = tokio::task::spawn_blocking(move || {
        buildbridge_machines::status_for(&container_name, provider)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;

    if is_live(runtime.state) {
        return Err(if provider.is_macos() {
            "Stop the machine before changing its hardware profile; starting it again gives it the new one. The name can be changed while it runs."
                .to_string()
        } else {
            "Stop the toolchain before changing its limits; starting it again gives it the new ones. The name can be changed while it runs."
                .to_string()
        });
    }
    if matches!(
        runtime.state,
        ContainerState::Missing | ContainerState::Unavailable
    ) {
        return Ok(ProfileChange::KeepContainer);
    }

    // A machine made before the disk moved to this host keeps macOS inside its container, so
    // removing that container would take the installation with it.
    if provider.is_macos() {
        let container_name = paths.container_name.clone();
        let layout = tokio::task::spawn_blocking(move || {
            buildbridge_machines::inspect_container_layout(&container_name)
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
        if !layout.is_some_and(|layout| layout.disk_on_host) {
            return Err(
                "This machine still keeps its macOS disk inside its container, so the container cannot be recreated for a new hardware profile; enable USB on this machine first, which moves the disk to this host."
                    .to_string(),
            );
        }
    }

    Ok(ProfileChange::RecreateContainer)
}
