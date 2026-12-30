//! iPhone passthrough: the host rule, the container's USB access, attach and detach.

use super::*;

/// After QEMU holds the phone: macOS enumerating it, then the CoreDevice pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum UsbAttachPhase {
    WaitingForMacos,
    Pairing,
    Completed,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct UsbAttachProgress {
    pub(crate) phase: UsbAttachPhase,
    #[ts(type = "number")]
    pub(crate) elapsed_seconds: u64,
    pub(crate) detail: String,
}

/// Installs the udev rule that stops usbmuxd from claiming iPhones on this host, through one
/// authorization prompt. Host-level, so it holds no machine.
pub async fn install_usb_release_rule(
    app: &Engine,
) -> Result<buildbridge_machines::HostUsbStatus, String> {
    let guard = begin_host_usb_operation(app)?;
    let staging = app.data_dir().join("usb");
    let installed = tokio::task::spawn_blocking(move || {
        buildbridge_machines::install_iphone_udev_rule(&staging).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?;
    drop(guard);

    installed
}
pub async fn remove_usb_release_rule(
    app: &Engine,
) -> Result<buildbridge_machines::HostUsbStatus, String> {
    let guard = begin_host_usb_operation(app)?;
    let removed = tokio::task::spawn_blocking(|| {
        buildbridge_machines::remove_iphone_udev_rule().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?;
    drop(guard);

    removed
}

/// Moves a container's macOS disk onto this host and recreates the container with the disk
/// bound in, the control socket, and USB access. Nothing on the disk changes; the signing
/// record is rebound to the new container because the keychain it describes moved with it.
pub async fn migrate_machine_for_usb(
    app: &Engine,
    machine_id: String,
    input: ConfirmInput,
) -> Result<MachineView, String> {
    if !input.confirmed {
        return Err("Confirm the container migration before continuing.".to_string());
    }
    let paths = MachinePaths::resolve(app, &machine_id)?;
    let profile = machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .clone();
    let guard = begin_machine_operation(app, &machine_id, "migrating_usb")?;
    let identity_path = paths.identity();
    let disk_dir = paths.disk_dir();
    let qmp_dir = paths.qmp_dir();
    let template_dir = template_dir_for(app, &machine_id)?;
    let container_name = paths.container_name.clone();
    let event_app = app.clone();
    let event_machine_id = machine_id.clone();
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        let options = buildbridge_machines::LaunchOptions {
            identity_path: &identity_path,
            disk_dir: &disk_dir,
            qmp_dir: &qmp_dir,
            usb: buildbridge_machines::resolve_usb_options(),
            template_dir: template_dir.as_deref(),
        };
        buildbridge_machines::migrate_disk_to_host(
            &container_name,
            &profile,
            &options,
            |progress| {
                emit_machine_progress(
                    &event_app,
                    USB_MIGRATION_PROGRESS_EVENT,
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
    let runtime = finish_operation(&cancel_probe, joined)?;
    if let (Some(container_id), Some(mut stored)) =
        (runtime.container_id, load_signing_provisioning(&paths)?)
    {
        stored.container_id = container_id;
        save_signing_provisioning(&paths, &stored)?;
    }
    app.notify_machines_changed();

    build_machine_view(app, &paths).await
}

/// Recreates the container from the machine's current profile so it picks up an option it was
/// created without — the phone's USB controller — with the disk, identity and signing kept.
/// macOS restarts once, which is the whole cost.
pub async fn rebuild_machine_container(
    app: &Engine,
    machine_id: String,
    input: ConfirmInput,
) -> Result<MachineView, String> {
    if !input.confirmed {
        return Err("Confirm the machine restart before continuing.".to_string());
    }
    let paths = MachinePaths::resolve(app, &machine_id)?;
    let profile = machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .clone();
    let guard = begin_machine_operation(app, &machine_id, "rebuilding_container")?;
    let identity_path = paths.identity();
    let disk_dir = paths.disk_dir();
    let qmp_dir = paths.qmp_dir();
    let template_dir = template_dir_for(app, &machine_id)?;
    let container_name = paths.container_name.clone();
    let event_app = app.clone();
    let event_machine_id = machine_id.clone();
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        let options = buildbridge_machines::LaunchOptions {
            identity_path: &identity_path,
            disk_dir: &disk_dir,
            qmp_dir: &qmp_dir,
            usb: buildbridge_machines::resolve_usb_options(),
            template_dir: template_dir.as_deref(),
        };
        buildbridge_machines::rebuild_container(&container_name, &profile, &options, |progress| {
            emit_machine_progress(
                &event_app,
                CONTAINER_REBUILD_PROGRESS_EVENT,
                &event_machine_id,
                progress,
            );
        })
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    let runtime = finish_operation(&cancel_probe, joined)?;
    // The container is new, so the keychain record has to point at it or signing reads as lost.
    if let (Some(container_id), Some(mut stored)) =
        (runtime.container_id, load_signing_provisioning(&paths)?)
    {
        stored.container_id = container_id;
        save_signing_provisioning(&paths, &stored)?;
    }
    clear_usb_attach_issue(app, &machine_id);
    app.notify_machines_changed();

    build_machine_view(app, &paths).await
}

/// Hands one host port to the running guest. The phone leaves this host until detached, or
/// until the machine stops.
pub async fn attach_usb_device(
    app: &Engine,
    machine_id: String,
    input: AttachUsbDeviceInput,
) -> Result<MachineView, String> {
    let paths = MachinePaths::resolve(app, &machine_id)?;
    let profile = machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .clone();
    if !profile.provider.is_macos() {
        return Err(
            "An Android toolchain takes no phone; plug it into this host and use adb.".to_string(),
        );
    }
    let access = load_mac_guest_access(&paths)?
        .ok_or_else(|| "Configure the macOS short username first.".to_string())?;
    if !buildbridge_machines::valid_usb_port_path(&input.port) {
        return Err("The USB port is not valid.".to_string());
    }
    let current = build_machine_view(app, &paths).await?;
    let guest_reset = buildbridge_machines::guest_reset_for_macos(
        current.guest.diagnostics.macos_version.as_deref(),
    );
    let guard = begin_machine_operation(app, &machine_id, "attaching_usb")?;
    let container_name = paths.container_name.clone();
    let provider = profile.provider;
    let socket = paths.qmp_endpoint(provider);
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        let runtime =
            buildbridge_machines::status(&container_name).map_err(|error| error.to_string())?;
        if runtime.state != ContainerState::Running {
            return Err("Start the machine before attaching a phone.".to_string());
        }
        // Read before the handover: a phone can re-enumerate while it is under way.
        let device_number = host_device_number(input.bus, &input.port);
        let device = buildbridge_machines::host_usb_status(None)
            .devices
            .into_iter()
            .find(|device| device.bus == input.bus && device.port == input.port)
            .ok_or_else(|| {
                "No Apple device is plugged into that port. Plug the phone in and refresh."
                    .to_string()
            })?;
        buildbridge_machines::attach_usb_device(
            &socket,
            &container_name,
            &device,
            guest_reset,
            buildbridge_machines::UsbAttachRoute::for_provider(provider),
        )
        .map(|attached| (attached, device_number))
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    let (attached, device_number) = finish_operation(&cancel_probe, joined)?;
    match attached.issue {
        Some(issue) if !attached.enumerated => {
            if let Ok(mut issues) = app.state().usb_attach_issues.lock() {
                issues.insert(machine_id.clone(), issue);
            }
        }
        _ => clear_usb_attach_issue(app, &machine_id),
    }
    if attached.enumerated {
        settle_attached_phone(
            app,
            &machine_id,
            &paths,
            profile.ssh_port,
            &access.username,
            PhoneHandover {
                provider: profile.provider,
                bus: attached.bus,
                port: attached.port.clone(),
                device_number,
                guest_reset,
            },
        )
        .await?;
    }

    build_machine_view(app, &paths).await
}

/// What the settling loop needs to hand a phone over again: an iPhone re-enumerates itself
/// once when a host first configures it, and a QEMU that receives no hot-plug events keeps a
/// dead handle unless the phone's new node is given to it.
pub(crate) struct PhoneHandover {
    pub(crate) provider: MachineProvider,
    pub(crate) bus: u8,
    pub(crate) port: String,
    /// The phone's device number when it was handed over, so one that changed since is seen.
    pub(crate) device_number: Option<u32>,
    pub(crate) guest_reset: bool,
}

/// How often a run looks whether its phone re-enumerated.
const FOLLOW_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);

/// Everything needed to keep one phone with the guest for as long as a run lasts.
pub(crate) struct PhoneFollower {
    pub(crate) endpoint: buildbridge_machines::QmpEndpoint,
    pub(crate) container_name: String,
    pub(crate) udid: String,
    pub(crate) guest_reset: bool,
    pub(crate) route: buildbridge_machines::UsbAttachRoute,
    pub(crate) scope: Arc<buildbridge_machines::OperationScope>,
}

impl PhoneFollower {
    /// Does the work, and hands the phone over again each time it re-enumerates meanwhile,
    /// which an iPhone does at any point macOS changes how it talks to it. Docker-OSX's QEMU
    /// follows its port by itself.
    pub(crate) fn during<T>(self, work: impl FnOnce() -> T) -> T {
        if self.route != buildbridge_machines::UsbAttachRoute::DeviceNode {
            return work();
        }
        std::thread::scope(|threads| {
            // Dropped when the work returns or panics, which ends the follower either way.
            let (_working, finished) = std::sync::mpsc::channel::<()>();
            threads.spawn(move || {
                let _operation = buildbridge_machines::enter_operation(Arc::clone(&self.scope));
                let mut settled = None;
                while finished.recv_timeout(FOLLOW_INTERVAL)
                    == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    let node =
                        buildbridge_machines::host_phone(&self.udid).map(|phone| phone.device_node);
                    if node.is_none() || node == settled {
                        continue;
                    }
                    let handed_over = match buildbridge_machines::phone_to_hand_over_again(
                        &self.endpoint,
                        &self.udid,
                    ) {
                        Some(phone) => buildbridge_machines::attach_usb_device(
                            &self.endpoint,
                            &self.container_name,
                            &phone,
                            self.guest_reset,
                            self.route,
                        )
                        .is_ok(),
                        None => true,
                    };
                    if handed_over {
                        settled = node;
                    }
                }
            });

            work()
        })
    }
}

/// The host kernel's device number for the phone on this port; it changes each time the phone
/// re-enumerates.
fn host_device_number(bus: u8, port: &str) -> Option<u32> {
    std::fs::read_to_string(format!("/sys/bus/usb/devices/{bus}-{port}/devnum"))
        .ok()
        .and_then(|text| text.trim().parse().ok())
}

/// After QEMU holds the phone: wait for macOS to register it, then pair with it, which raises
/// the Trust prompt on the phone. Attaching is one click from the person's side; the phases are
/// reported so the wait reads as a wait.
pub(crate) async fn settle_attached_phone(
    app: &Engine,
    machine_id: &str,
    paths: &MachinePaths,
    ssh_port: u16,
    username: &str,
    handover: PhoneHandover,
) -> Result<(), String> {
    let guard = begin_machine_operation(app, machine_id, "settling_phone")?;
    let identity_path = paths.guest_identity();
    let known_hosts_path = paths.known_hosts();
    let endpoint = paths.qmp_endpoint(handover.provider);
    let container_name = paths.container_name.clone();
    let route = buildbridge_machines::UsbAttachRoute::for_provider(handover.provider);
    let event_app = app.clone();
    let event_machine_id = machine_id.to_string();
    let username = username.to_string();
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        let started = std::time::Instant::now();
        let report = |phase: UsbAttachPhase, detail: &str| {
            emit_machine_progress(
                &event_app,
                USB_ATTACH_PROGRESS_EVENT,
                &event_machine_id,
                UsbAttachProgress {
                    phase,
                    elapsed_seconds: started.elapsed().as_secs(),
                    detail: detail.to_string(),
                },
            );
        };
        report(
            UsbAttachPhase::WaitingForMacos,
            "macOS is enumerating the phone; this can take a minute and a half",
        );
        let mut devices = Vec::new();
        let mut device_number = handover.device_number;
        while started.elapsed() < std::time::Duration::from_secs(90) {
            devices = buildbridge_machines::list_guest_devices(
                ssh_port,
                &username,
                &identity_path,
                &known_hosts_path,
            )
            .unwrap_or_default();
            if devices
                .iter()
                .any(|device| device.transport_type == buildbridge_machines::TransportType::Wired)
            {
                break;
            }
            // By node, a phone that re-enumerated on the host is handed over again by its new
            // node; QEMU would otherwise keep a dead handle and macOS would never see it.
            if route == buildbridge_machines::UsbAttachRoute::DeviceNode {
                let current = host_device_number(handover.bus, &handover.port);
                if current.is_some() && current != device_number {
                    device_number = current;
                    if let Some(device) = buildbridge_machines::host_usb_status(None)
                        .devices
                        .into_iter()
                        .find(|device| device.bus == handover.bus && device.port == handover.port)
                    {
                        report(
                            UsbAttachPhase::WaitingForMacos,
                            "The phone re-enumerated; handing it to QEMU again by its new device node",
                        );
                        if let Err(error) = buildbridge_machines::attach_usb_device(
                            &endpoint,
                            &container_name,
                            &device,
                            handover.guest_reset,
                            route,
                        ) {
                            report(UsbAttachPhase::WaitingForMacos, &error.to_string());
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
        let wired = devices
            .iter()
            .find(|device| device.transport_type == buildbridge_machines::TransportType::Wired);
        match wired {
            Some(device)
                if device.pairing_state != buildbridge_machines::PairingState::Paired =>
            {
                if let Some(udid) = &device.udid {
                    report(
                        UsbAttachPhase::Pairing,
                        "Unlock the phone and tap Trust when it asks about this computer",
                    );
                    if let Ok(paired) = buildbridge_machines::pair_guest_device(
                        ssh_port,
                        &username,
                        &identity_path,
                        &known_hosts_path,
                        udid,
                    ) {
                        devices = paired;
                    }
                }
            }
            _ => {}
        }
        report(UsbAttachPhase::Completed, "Done");
        Ok::<_, String>(devices)
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    let devices = finish_operation(&cancel_probe, joined)?;
    if let Ok(mut cache) = app.state().guest_devices.lock() {
        cache.insert(machine_id.to_string(), devices);
    }

    Ok(())
}
pub async fn detach_usb_device(app: &Engine, machine_id: String) -> Result<MachineView, String> {
    let paths = MachinePaths::resolve(app, &machine_id)?;
    let provider = machines::load_registry(app)?
        .find(&machine_id)?
        .config
        .provider;
    let guard = begin_machine_operation(app, &machine_id, "detaching_usb")?;
    let socket = paths.qmp_endpoint(provider);
    let scope = guard.scope();
    let cancel_probe = Arc::clone(&scope);
    let joined = tokio::task::spawn_blocking(move || {
        let _operation = buildbridge_machines::enter_operation(scope);
        buildbridge_machines::detach_usb_device(&socket).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string());
    drop(guard);
    finish_operation(&cancel_probe, joined)?;
    clear_usb_attach_issue(app, &machine_id);

    build_machine_view(app, &paths).await
}

pub(crate) fn clear_usb_attach_issue(app: &Engine, machine_id: &str) {
    if let Ok(mut issues) = app.state().usb_attach_issues.lock() {
        issues.remove(machine_id);
    }
}
