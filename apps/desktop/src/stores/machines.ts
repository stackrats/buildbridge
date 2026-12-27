// Every managed machine, macOS or Android, each with its own session: the last backend view,
// the client's in-flight operation, live progress for each long operation, and bounded logs.
// Sessions are keyed by machine id so switching machines in the sidebar never loses state.

import { computed, reactive } from 'vue';

import { useBackend, type DragDropEvent, type Unlisten } from '../lib/backend';
import { describeError, pushBounded } from '../lib/utils';
import { formatTime } from '../lib/format';
import type { LogLine } from '../components/ui/LogView.vue';
import { deriveJourney, summarizeJourney, type JourneyStep } from '../model/steps';
import { androidOutputLabel } from '../model/android-outputs';
import { appleUploadBlocker, type AppleArchiveUpload } from '../model/apple-upload';
import { androidDeviceApks, type AndroidDeviceRun } from '../model/android-device';
import { liveReloadUrlIssue } from '../model/live-reload';
import { googlePlayUploadBlocker, type GooglePlayUpload } from '../model/google-play-upload';
import type { StoreBuildsState } from '../model/version';
import { useMachineOrder } from './machine-order';
import type {
    AdoptPodfileLockResult,
    AndroidBuildProgress,
    AndroidDevices,
    AndroidDeviceRunInput,
    AndroidDeviceRunProgress,
    AndroidDeviceRunResult,
    AndroidReleaseProgress,
    AndroidArchitecture,
    AndroidReleaseOutputs,
    ProjectVersionInput,
    AppleArchiveProgress,
    AppleDeviceRunProgress,
    AppleProjectProgress,
    ContainerRebuildProgress,
    DeviceSigningProgress,
    DiskMigrationProgress,
    GuestOptimizationsView,
    GooglePlayConnection,
    GooglePlayUploadResult,
    ImportMacXcodeResult,
    LaunchProgress,
    MachineConfig,
    MachineView,
    MachineListView,
    MachineTemplateSummary,
    SafariInspectorResult,
    SigningProvisioningProgress,
    StopAllMachinesResult,
    TemplateSaveProgress,
    UnsignedBuildTarget,
    UsbAttachProgress,
    XcodeDownloadProgress,
    XcodeImportProgress,
} from '../types/backend';

import {
    activityLabel,
    busyKeyLabel,
    busyKeyStep,
    operationLabel,
    operationStep,
    type OperationId,
} from '../model/operations';

export { activityLabel, busyKeyLabel, operationLabel };
export type { OperationId };

const LOG_LIMIT = 600;

export interface MachineSession {
    id: string;
    view: MachineView | null;
    loading: boolean;
    error: string | null;
    notice: string | null;
    operation: OperationId | null;
    operationStartedAt: number | null;
    /** A stop was requested and the operation has not returned yet. */
    cancelling: boolean;
    /** A refresh the person asked for is in flight. */
    refreshing: boolean;
    /** The optimizer catalogue with this guest's state, once asked for. */
    optimizations: GuestOptimizationsView | null;
    optimizationsLoading: boolean;
    launch: LaunchProgress | null;
    xcode: XcodeImportProgress | null;
    xcodeImport: ImportMacXcodeResult | null;
    /** An Xcode archive downloading through the app's own window, until it is imported. */
    xcodeDownload: XcodeDownloadProgress | null;
    signing: SigningProvisioningProgress | null;
    project: AppleProjectProgress | null;
    archive: AppleArchiveProgress | null;
    archiveUpload: AppleArchiveUpload | null;
    /** An Android machine's sync and debug build; they share the build log. */
    androidBuild: AndroidBuildProgress | null;
    /** An Android machine's signed release; it shares the archive log. */
    androidRelease: AndroidReleaseProgress | null;
    androidDevices: AndroidDevices | null;
    androidDevicesLoading: boolean;
    androidDevicesError: string | null;
    androidDeviceSerial: string;
    androidDeviceApk: 'debug' | 'release';
    androidDeviceRun: AndroidDeviceRun | null;
    /** An Android device run's phases and its app log, the iPhone console's counterpart. */
    androidDevice: AndroidDeviceRunProgress | null;
    googlePlayConnection: GooglePlayConnection | null;
    googlePlayConnectionLoading: boolean;
    googlePlayConnectionError: string | null;
    googlePlayUpload: GooglePlayUpload | null;
    /** The store's answer about the builds it holds, once asked from a version field. */
    storeBuilds: StoreBuildsState | null;
    usbMigration: DiskMigrationProgress | null;
    /** Rebuilding the container from its profile. */
    rebuild: ContainerRebuildProgress | null;
    /** After QEMU holds the phone: macOS enumerating it, then pairing. */
    usbAttach: UsbAttachProgress | null;
    deviceSigning: DeviceSigningProgress | null;
    device: AppleDeviceRunProgress | null;
    /** The iPhone run's frozen dev server URL, independent of the next run's draft. */
    deviceLiveReloadUrl: string | null;
    buildLog: LogLine[];
    archiveLog: LogLine[];
    /** The app's own console while it runs on the phone; an Android machine's app log too. */
    deviceLog: LogLine[];
    /** The guest's Podfile.lock adopted into the project, until the next test build. */
    lockAdoption: AdoptPodfileLockResult | null;
    /** Saving this machine as a template, while it runs. */
    templateSave: TemplateSaveProgress | null;
    /** The name the template is being saved under; kept after a failure so it can be named. */
    templateSaveName: string | null;
    /** A clone's bootstrap was tried once this session; a failure then waits for the person. */
    templateAdoptTried: boolean;
    activity: LogLine[];
    lastFailure: { operation: OperationId; message: string; at: number } | null;
}

const state = reactive({
    list: null as MachineListView | null,
    listLoading: false,
    listError: null as string | null,
    stoppingAll: false,
    stopAllResult: null as StopAllMachinesResult | null,
    stopAllError: null as string | null,
    sessions: {} as Record<string, MachineSession>,
    dragActive: false,
    lastDrop: null as { paths: string[]; at: number } | null,
    templates: [] as MachineTemplateSummary[],
    templatesLoading: false,
    templatesError: null as string | null,
});

let unlisteners: Unlisten[] = [];
/** Host ADB listings in flight, by machine id, so a refresh can share a quiet probe's answer. */
const androidListings = new Map<string, Promise<void>>();
let listeningPromise: Promise<void> | null = null;
let refreshTimers: Record<string, ReturnType<typeof setTimeout>> = {};
/** Machines the list last showed saving a template from another buildbridge process. */
let foreignTemplateSaves = new Set<string>();

function createSession(id: string): MachineSession {
    return {
        id,
        view: null,
        loading: false,
        error: null,
        notice: null,
        operation: null,
        operationStartedAt: null,
        cancelling: false,
        refreshing: false,
        optimizations: null,
        optimizationsLoading: false,
        launch: null,
        xcode: null,
        xcodeImport: null,
        xcodeDownload: null,
        signing: null,
        project: null,
        archive: null,
        archiveUpload: null,
        androidBuild: null,
        androidRelease: null,
        androidDevices: null,
        androidDevicesLoading: false,
        androidDevicesError: null,
        androidDeviceSerial: '',
        androidDeviceApk: 'debug',
        androidDeviceRun: null,
        androidDevice: null,
        googlePlayConnection: null,
        googlePlayConnectionLoading: false,
        googlePlayConnectionError: null,
        googlePlayUpload: null,
        storeBuilds: null,
        usbMigration: null,
        rebuild: null,
        usbAttach: null,
        deviceSigning: null,
        device: null,
        deviceLiveReloadUrl: null,
        buildLog: [],
        archiveLog: [],
        deviceLog: [],
        lockAdoption: null,
        templateSave: null,
        templateSaveName: null,
        templateAdoptTried: false,
        activity: [],
        lastFailure: null,
    };
}

function session(id: string): MachineSession {
    state.sessions[id] ??= createSession(id);
    return state.sessions[id];
}

/** One reading of host ADB's device list; a failure is kept as the step's diagnostic. */
async function listAndroidDevices(target: MachineSession): Promise<void> {
    target.androidDevicesError = null;
    try {
        target.androidDevices = await useBackend().listAndroidDevices(target.id);
        const ready = target.androidDevices.devices.filter((device) => device.state === 'device');
        if (!ready.some((device) => device.serial === target.androidDeviceSerial)) {
            target.androidDeviceSerial = ready.length === 1 ? ready[0]!.serial : '';
        }
    } catch (error) {
        target.androidDevices = null;
        target.androidDevicesError = describeError(error);
    }
}

function note(target: MachineSession, text: string, tone: LogLine['tone'] = 'system'): void {
    pushBounded(target.activity, { text: `${formatTime(Date.now())}  ${text}`, tone }, LOG_LIMIT);
}

function applyView(target: MachineSession, view: MachineView): void {
    target.view = view;
    if (target.archiveUpload?.sha256 !== view.archive?.ipa.sha256) {
        target.archiveUpload = null;
    }
    if (target.googlePlayUpload?.sha256 !== view.android?.release?.aab?.sha256) {
        target.googlePlayUpload = null;
    }
    if (
        target.androidDeviceRun &&
        !androidDeviceApks(view.android).some(
            (apk) =>
                apk.value === target.androidDeviceRun!.kind &&
                apk.artifact.sha256 === target.androidDeviceRun!.sha256,
        )
    ) {
        target.androidDeviceRun = null;
    }
    maybeAdoptTemplate(target);
}

/**
 * A clone bootstraps itself: once its macOS answers, the identity the template recorded is
 * pinned and the clone's own key is installed through the template's. Tried once per session
 * so a failure is shown on the trust step rather than retried on every probe.
 */
function maybeAdoptTemplate(target: MachineSession): void {
    const view = target.view;
    if (
        !view?.template ||
        state.stoppingAll ||
        target.templateAdoptTried ||
        target.operation !== null ||
        view.busyOperation !== null ||
        !view.guest.ssh.reachable ||
        view.guest.ssh.trust === 'mismatch'
    ) {
        return;
    }
    const needsPin = view.guest.ssh.trust === 'untrusted';
    const needsKey = !view.guest.diagnostics.authenticated;
    if (!needsPin && !needsKey) {
        return;
    }
    target.templateAdoptTried = true;
    void adoptTemplate(target.id);
}

async function loadTemplates(): Promise<void> {
    state.templatesLoading = true;
    try {
        state.templates = await useBackend().listMachineTemplates();
        state.templatesError = null;
    } catch (error) {
        state.templatesError = describeError(error);
    } finally {
        state.templatesLoading = false;
    }
}

/**
 * A save another buildbridge process runs — the command line beside this window — is known
 * only by the lock it holds, since no event from that process reaches this one. When the lock
 * is gone the templates are read again, so the one it made appears.
 */
function noticeForeignTemplateSaves(): void {
    const current = new Set(
        (state.list?.machines ?? [])
            .filter(
                (machine) =>
                    machine.busyOperation === 'saving_template' &&
                    state.sessions[machine.id]?.operation !== 'save-template',
            )
            .map((machine) => machine.id),
    );
    const finished = [...foreignTemplateSaves].some((id) => !current.has(id));
    foreignTemplateSaves = current;
    if (finished) {
        void loadTemplates();
    }
}

function adoptTemplate(id: string) {
    return runOperation(id, 'template-adopt', () => useBackend().adoptTemplateGuest(id), {
        started: 'Pinning the template’s identity and installing this machine’s key',
        finished: 'Adopted. The clone is reachable with its own key; the template’s is retired.',
    });
}

async function loadList(): Promise<void> {
    state.listLoading = true;
    try {
        state.list = await useBackend().listMachines();
        state.listError = null;
        const known = new Set(state.list.machines.map((machine) => machine.id));
        for (const id of Object.keys(state.sessions)) {
            if (!known.has(id)) {
                delete state.sessions[id];
            }
        }
        noticeForeignTemplateSaves();
    } catch (error) {
        state.listError = describeError(error);
    } finally {
        state.listLoading = false;
    }
}

async function refreshMachine(id: string, options: { silent?: boolean } = {}): Promise<void> {
    const target = session(id);
    if (!options.silent) {
        target.loading = target.view === null;
        target.refreshing = true;
    }
    try {
        applyView(target, await useBackend().getMachine(id));
        if (!options.silent) {
            target.error = null;
        }
    } catch (error) {
        target.error = describeError(error);
    } finally {
        target.loading = false;
        target.refreshing = false;
    }
}

/** The backend handles cancellation and safe stopping; every machine still gets a fresh view. */
async function stopAll(): Promise<StopAllMachinesResult | null> {
    if (state.stoppingAll) return null;
    state.stoppingAll = true;
    state.stopAllResult = null;
    state.stopAllError = null;
    let result: StopAllMachinesResult | null = null;
    try {
        result = await useBackend().stopAllMachines();
        state.stopAllResult = result;
        return result;
    } catch (error) {
        state.stopAllError = describeError(error);
        return null;
    } finally {
        await loadList();
        const ids = new Set([
            ...Object.keys(state.sessions),
            ...(state.list?.machines.map((machine) => machine.id) ?? []),
            ...(result?.results.map((machine) => machine.machineId) ?? []),
        ]);
        await Promise.all([...ids].map((id) => refreshMachine(id, { silent: true })));
        for (const machine of result?.results ?? []) {
            const target = session(machine.machineId);
            if (machine.outcome === 'failed') {
                const message = machine.error ?? 'The machine could not be stopped.';
                target.error = message;
                target.notice = null;
                target.lastFailure = { operation: 'stop', message, at: Date.now() };
                note(target, message, 'stderr');
            } else {
                const message =
                    machine.outcome === 'stopped'
                        ? 'Stopped. Machine disks and retained builds are kept.'
                        : 'Already stopped. Machine disks and retained builds are kept.';
                target.notice = message;
                if (target.lastFailure?.operation === 'stop') {
                    if (target.error === target.lastFailure.message) target.error = null;
                    target.lastFailure = null;
                }
                note(target, message, 'success');
            }
        }
        state.stoppingAll = false;
    }
}

function scheduleRefresh(id: string): void {
    if (refreshTimers[id]) {
        clearTimeout(refreshTimers[id]);
    }
    refreshTimers[id] = setTimeout(() => {
        delete refreshTimers[id];
        const target = state.sessions[id];
        if (target && target.operation === null) {
            void refreshMachine(id, { silent: true });
        }
        void loadList();
    }, 150);
}

type OperationResult = MachineView | { view: MachineView };

/** Operations return the machine's new view, or nothing when they changed nothing about it. */
type OperationOutcome =
    | OperationResult
    | AndroidDeviceRunResult
    | GooglePlayUploadResult
    | undefined;

async function runOperation<R extends OperationOutcome>(
    id: string,
    operation: OperationId,
    work: () => Promise<R>,
    options: {
        started?: string;
        finished?: string | ((result: R) => string);
        /** What a stop means for this operation, when it is not "nothing changed". */
        stopped?: string;
    } = {},
): Promise<R | null> {
    const target = session(id);
    if (state.stoppingAll) {
        target.notice = 'Machines are being stopped. Wait for Stop all machines to finish.';
        return null;
    }
    if (target.operation !== null) {
        target.error = 'Another operation is still running on this machine. Wait for it to finish.';
        return null;
    }
    target.operation = operation;
    target.operationStartedAt = Date.now();
    // Template adoption can start during a background probe; it is not a new visit.
    if (operation !== 'template-adopt') {
        useMachineOrder().markUsed(id);
    }
    target.error = null;
    target.notice = null;
    if (options.started) {
        note(target, options.started);
    }
    try {
        const result = await work();
        const outcome = result as OperationOutcome;
        if (outcome && 'machineId' in outcome) applyView(target, outcome);
        else if (outcome && 'view' in outcome) applyView(target, outcome.view);
        const finished =
            typeof options.finished === 'function' ? options.finished(result) : options.finished;
        if (finished) {
            target.notice = finished;
            note(target, finished, 'success');
        }
        target.lastFailure = null;
        return result;
    } catch (error) {
        const message = describeError(error);
        if (target.cancelling || message === 'Stopped.') {
            // A stop the user asked for is an outcome, not a failure.
            target.notice = options.stopped ?? 'Stopped. Nothing already retained was changed.';
            note(target, 'Stopped by request.');
            return null;
        }
        target.error = message;
        target.lastFailure = { operation, message, at: Date.now() };
        note(target, message, 'stderr');
        return null;
    } finally {
        target.operation = null;
        target.operationStartedAt = null;
        target.cancelling = false;
        void loadList();
    }
}

async function listenForEvents(): Promise<void> {
    if (listeningPromise) {
        return listeningPromise;
    }
    listeningPromise = (async () => {
        const backend = useBackend();
        unlisteners = await Promise.all([
            backend.onMachineChanged((event) => {
                if (event.machineId) {
                    scheduleRefresh(event.machineId);
                } else {
                    void loadList();
                    for (const id of Object.keys(state.sessions)) {
                        scheduleRefresh(id);
                    }
                }
            }),
            backend.onLaunchProgress((event) => {
                const target = session(event.machineId);
                target.launch = event;
                note(target, event.detail);
            }),
            backend.onXcodeProgress((event) => {
                session(event.machineId).xcode = event;
            }),
            backend.onXcodeDownloadProgress((event) => {
                const target = session(event.machineId);
                const wasFinished = target.xcodeDownload?.state === 'finished';
                target.xcodeDownload = event;
                if (event.state === 'finished' && !wasFinished) {
                    note(target, `Downloaded ${event.fileName} from Apple.`);
                    // The archive is here: import it without another click, unless the machine is
                    // busy, in which case the step offers the import.
                    if (target.operation === null && target.view?.busyOperation == null) {
                        void useMachinesStore().importXcode(event.machineId, event.path);
                    }
                } else if (event.state === 'failed') {
                    note(target, `The download of ${event.fileName} from Apple failed.`, 'stderr');
                }
            }),
            backend.onSigningProgress((event) => {
                session(event.machineId).signing = event;
            }),
            backend.onProjectProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.project?.phase !== event.phase;
                target.project = event;
                if (phaseChanged) {
                    pushBounded(
                        target.buildLog,
                        { text: `— ${event.detail}`, tone: 'system' },
                        LOG_LIMIT,
                    );
                }
                if (event.logLine) {
                    pushBounded(target.buildLog, { text: event.logLine }, LOG_LIMIT);
                }
            }),
            backend.onArchiveProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.archive?.phase !== event.phase;
                target.archive = event;
                if (phaseChanged) {
                    pushBounded(
                        target.archiveLog,
                        { text: `— ${event.detail}`, tone: 'system' },
                        LOG_LIMIT,
                    );
                }
                if (event.logLine) {
                    pushBounded(target.archiveLog, { text: event.logLine }, LOG_LIMIT);
                }
            }),
            backend.onAndroidBuildProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.androidBuild?.phase !== event.phase;
                target.androidBuild = event;
                if (phaseChanged) {
                    pushBounded(
                        target.buildLog,
                        { text: `— ${event.detail}`, tone: 'system' },
                        LOG_LIMIT,
                    );
                }
                if (event.logLine) {
                    pushBounded(target.buildLog, { text: event.logLine }, LOG_LIMIT);
                }
            }),
            backend.onAndroidDeviceProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.androidDevice?.phase !== event.phase;
                target.androidDevice = event;
                if (phaseChanged) {
                    pushBounded(
                        target.deviceLog,
                        { text: `— ${event.detail}`, tone: 'system' },
                        LOG_LIMIT,
                    );
                }
                // The app log is not throttled like build output: every line lands.
                for (const line of event.logLines) {
                    pushBounded(target.deviceLog, { text: line }, LOG_LIMIT);
                }
            }),
            backend.onAndroidReleaseProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.androidRelease?.phase !== event.phase;
                target.androidRelease = event;
                if (phaseChanged) {
                    pushBounded(
                        target.archiveLog,
                        { text: `— ${event.detail}`, tone: 'system' },
                        LOG_LIMIT,
                    );
                }
                if (event.logLine) {
                    pushBounded(target.archiveLog, { text: event.logLine }, LOG_LIMIT);
                }
            }),
            backend.onUsbMigrationProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.usbMigration?.phase !== event.phase;
                target.usbMigration = event;
                if (phaseChanged) {
                    note(target, event.detail);
                }
            }),
            backend.onContainerRebuildProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.rebuild?.phase !== event.phase;
                target.rebuild = event;
                if (phaseChanged) {
                    note(target, event.detail);
                }
            }),
            backend.onTemplateProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.templateSave?.phase !== event.phase;
                target.templateSave = event;
                if (phaseChanged) {
                    note(target, event.detail);
                }
            }),
            backend.onUsbAttachProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.usbAttach?.phase !== event.phase;
                target.usbAttach = event;
                if (phaseChanged) {
                    note(target, event.detail);
                }
            }),
            backend.onDeviceSigningProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.deviceSigning?.phase !== event.phase;
                target.deviceSigning = event;
                if (phaseChanged) {
                    note(target, event.detail);
                }
            }),
            backend.onDeviceProgress((event) => {
                const target = session(event.machineId);
                const phaseChanged = target.device?.phase !== event.phase;
                target.device = event;
                if (phaseChanged) {
                    pushBounded(
                        target.deviceLog,
                        { text: `— ${event.detail}`, tone: 'system' },
                        LOG_LIMIT,
                    );
                }
                // The app console is not throttled like build output: every line lands.
                for (const line of event.logLines) {
                    pushBounded(target.deviceLog, { text: line }, LOG_LIMIT);
                }
            }),
            backend.onDragDrop((event: DragDropEvent) => {
                if (event.type === 'enter' || event.type === 'over') {
                    state.dragActive = true;
                } else if (event.type === 'leave') {
                    state.dragActive = false;
                } else if (event.type === 'drop') {
                    state.dragActive = false;
                    state.lastDrop = { paths: event.paths, at: Date.now() };
                }
            }),
        ]);
    })();
    return listeningPromise;
}

/** Whether a machine is an Android toolchain, from its view or the list row. */
function androidMachine(id: string): boolean {
    const provider =
        state.sessions[id]?.view?.profile.provider ??
        state.list?.machines.find((machine) => machine.id === id)?.config.provider;
    return provider === 'android_toolchain';
}

/** The step the in-flight or native operation belongs to, for the step lists. */
function runningStepFor(id: string): string | null {
    const target = state.sessions[id];
    if (!target) {
        return null;
    }
    if (target.operation && operationStep[target.operation]) {
        return operationStep[target.operation] ?? null;
    }
    const busy = target.view?.busyOperation;
    return busy ? (busyKeyStep[busy] ?? null) : null;
}

/** The operation behind `runningStepFor`, for the summaries and strips that name it. */
function runningOperationFor(id: string): string | null {
    const target = state.sessions[id];
    return target?.operation ?? target?.view?.busyOperation ?? null;
}

/** Whether the running operation has arrived at its live stage: the app is up on the phone. */
function runningLiveFor(id: string): boolean {
    const target = state.sessions[id];
    return (
        runningStepFor(id) === 'run-device' &&
        (target?.device?.phase === 'running' || target?.androidDevice?.phase === 'running')
    );
}

/**
 * A template being saved from one machine: this client's, with its name and progress, or
 * another buildbridge process's, known only by the lock it holds.
 */
export interface TemplateSaveActivity {
    machineId: string;
    machineName: string;
    /** Unknown for a save another process runs. */
    name: string | null;
    progress: TemplateSaveProgress | null;
    /** Started by this client, so it can be stopped from here. */
    own: boolean;
    cancelling: boolean;
}

export interface TemplateSaveFailure {
    machineId: string;
    machineName: string;
    name: string | null;
    message: string;
    at: number;
}

function machineNameFor(id: string): string {
    return (
        state.sessions[id]?.view?.profile.name ??
        state.list?.machines.find((machine) => machine.id === id)?.config.name ??
        id
    );
}

/** Every template save under way, from this client or another process, in list order. */
function templateSavesFor(): TemplateSaveActivity[] {
    const saves: TemplateSaveActivity[] = [];
    for (const machine of state.list?.machines ?? []) {
        const target = state.sessions[machine.id];
        if (target?.operation === 'save-template') {
            saves.push({
                machineId: machine.id,
                machineName: machine.config.name,
                name: target.templateSaveName,
                progress: target.templateSave,
                own: true,
                cancelling: target.cancelling,
            });
        } else if (machine.busyOperation === 'saving_template') {
            saves.push({
                machineId: machine.id,
                machineName: machine.config.name,
                name: null,
                progress: null,
                own: false,
                cancelling: false,
            });
        }
    }
    return saves;
}

/**
 * Saves that failed and have not been followed by a successful operation on their machine,
 * the lifetime a step gives its own failure.
 */
function templateSaveFailuresFor(): TemplateSaveFailure[] {
    return Object.values(state.sessions).flatMap((target) => {
        const failure = target.lastFailure;
        if (
            !failure ||
            failure.operation !== 'save-template' ||
            target.operation === 'save-template'
        ) {
            return [];
        }
        return [
            {
                machineId: target.id,
                machineName: machineNameFor(target.id),
                name: target.templateSaveName,
                message: failure.message,
                at: failure.at,
            },
        ];
    });
}

export function useMachinesStore() {
    return {
        state,
        machines: computed(() => state.list?.machines ?? []),
        sidebarMachines: computed(() => useMachineOrder().sortSidebar(state.list?.machines ?? [])),
        dashboardMachines: computed(() =>
            useMachineOrder().sortDashboard(state.list?.machines ?? []),
        ),
        host: computed(() => state.list?.host ?? null),
        stoppingAll: computed(() => state.stoppingAll),
        stopAllResult: computed(() => state.stopAllResult),
        stopAllError: computed(() => state.stopAllError),
        stopAll,
        session,
        loadList,
        refreshMachine,
        listenForEvents,
        dispose(): void {
            for (const unlisten of unlisteners) {
                unlisten();
            }
            unlisteners = [];
            listeningPromise = null;
            for (const timer of Object.values(refreshTimers)) {
                clearTimeout(timer);
            }
            refreshTimers = {};
        },

        /** The step the in-flight or native operation belongs to, for the step lists. */
        runningStep: runningStepFor,
        /** The operation itself, so a step that hosts several can say which one. */
        runningOperation: runningOperationFor,
        /** Whether that operation has arrived at its live stage: the app up on the phone. */
        runningLive: runningLiveFor,
        /** Template saves under way on any machine, for the Templates page and the sidebar. */
        templateSaves: templateSavesFor,
        /** Template saves that failed, until their machine's next operation succeeds. */
        templateSaveFailures: templateSaveFailuresFor,

        /**
         * The machine's journey: exact once its view has been probed, coarse from the list
         * summary before that, so the overview and the sidebar can always say where it is.
         */
        journey(id: string): JourneyStep[] {
            const view = state.sessions[id]?.view;
            if (view) {
                return deriveJourney(view, {
                    runningStep: runningStepFor(id),
                    runningOperation: runningOperationFor(id),
                    runningLive: runningLiveFor(id),
                    androidDeviceRun: state.sessions[id]?.androidDeviceRun,
                });
            }
            const summary = state.list?.machines.find((machine) => machine.id === id);
            return summary
                ? summarizeJourney(summary, state.list?.host ?? null, runningStepFor(id))
                : [];
        },

        async createMachine(
            profile: MachineConfig,
            templateId: string | null = null,
        ): Promise<string | null> {
            const previous = new Set(state.list?.machines.map((machine) => machine.id));
            state.list = await useBackend().createMachine(profile, templateId);
            if (templateId) {
                void loadTemplates();
            }
            const created = state.list.machines.find((machine) => !previous.has(machine.id));
            return created?.id ?? null;
        },

        async deleteMachine(id: string): Promise<boolean> {
            const target = session(id);
            target.error = null;
            try {
                state.list = await useBackend().deleteMachine(id);
                delete state.sessions[id];
                return true;
            } catch (error) {
                target.error = describeError(error);
                return false;
            }
        },

        launch: (id: string) => {
            // Progress kept from an earlier start would label this one until its first event.
            session(id).launch = null;
            const android = androidMachine(id);
            return runOperation(id, 'launch', () => useBackend().launchMachine(id), {
                started: 'Starting the machine',
                finished: android
                    ? 'The Android toolchain is running; approve a project next.'
                    : 'The macOS machine is running; the Install step shows what comes next.',
            });
        },
        loadTemplates,
        adoptTemplate: (id: string) => {
            session(id).templateAdoptTried = true;
            return adoptTemplate(id);
        },
        /**
         * Shuts macOS down and saves the disk; the machine is stopped afterwards. The save runs
         * on its own for minutes, so the caller need not wait on it: the progress shows on the
         * machine's launch step, on the Templates page and in the sidebar until it ends.
         */
        saveTemplate: (id: string, name: string) => {
            return runOperation(
                id,
                'save-template',
                async () => {
                    const target = session(id);
                    target.templateSave = null;
                    target.templateSaveName = name;
                    const template = await useBackend().saveMachineTemplate(id, name);
                    state.templates = [
                        template,
                        ...state.templates.filter((entry) => entry.id !== template.id),
                    ];
                    return undefined;
                },
                {
                    started: `Saving ${name}; macOS shuts down first and the machine stays stopped`,
                    finished: `Template ${name} saved. Start the machine again when you need it.`,
                    stopped: `Saving ${name} was stopped; the partial template was removed and the machine stays stopped.`,
                },
            ).then(async (result) => {
                await refreshMachine(id, { silent: true });
                return result;
            });
        },
        async deleteTemplate(templateId: string): Promise<void> {
            state.templates = await useBackend().deleteMachineTemplate(templateId);
        },
        stop: (id: string) =>
            runOperation(id, 'stop', () => useBackend().stopMachine(id), {
                started: 'Stopping the machine safely',
                finished: 'Stopped. The macOS disk is retained and resumes on the next start.',
            }),
        /**
         * A stop and a start, for the one thing only a fresh QEMU fixes: a phone it has already
         * opened once in this session and can no longer read.
         */
        restartMachine: async (id: string) => {
            const stopped = await runOperation(id, 'stop', () => useBackend().stopMachine(id), {
                started: 'Stopping the machine safely',
            });
            if (!stopped) {
                return null;
            }
            session(id).launch = null;
            return runOperation(id, 'launch', () => useBackend().launchMachine(id), {
                started: 'Starting the machine again',
                finished: 'The machine is running again. Attach the phone once it is up.',
            });
        },
        configure: (id: string, profile: MachineConfig) =>
            runOperation(id, 'configure', () => useBackend().configureMachine(id, profile), {
                finished: 'Machine profile saved.',
            }),
        configureGuestAccess: (id: string, username: string) =>
            runOperation(
                id,
                'guest-access',
                () => useBackend().configureGuestAccess(id, username),
                {
                    finished:
                        'Access key ready. Install it with the macOS password, or add it from the guest Terminal.',
                },
            ),
        authorizeGuestKey: async (id: string, username: string, password: string) => {
            const result = await runOperation(
                id,
                'guest-authorize',
                () => useBackend().authorizeGuestKey(id, username, password),
                {
                    started:
                        'Installing the access key over one password-authenticated SSH session',
                    finished: (view) =>
                        view.guest.diagnostics.authenticated
                            ? 'Key installed. buildbridge signs in with its own key from now on; the password was discarded.'
                            : 'The key was written, but signing in with it still fails. See the step for the reason.',
                },
            );
            if (!result) {
                // The username and key are kept even when the password was rejected, so the
                // Terminal route can show its commands.
                void refreshMachine(id, { silent: true });
            }
            return result;
        },
        trustGuest: (id: string, fingerprint: string) =>
            runOperation(id, 'trust', () => useBackend().trustGuest(id, fingerprint), {
                finished: 'Guest identity pinned. A changed key will be rejected from now on.',
            }),
        forgetTrust: (id: string) =>
            runOperation(id, 'forget-trust', () => useBackend().forgetGuestTrust(id), {
                finished: 'Identity pin removed. Verify and trust the new fingerprint.',
            }),
        /** Opens Apple's downloads page in the app; the `.xip` then arrives on its own. */
        downloadXcode: async (id: string, query: string) => {
            const target = session(id);
            target.error = null;
            try {
                await useBackend().downloadXcode(id, query);
                note(target, `Apple's downloads page opened, searched for ${query}.`);
            } catch (error) {
                target.error = describeError(error);
            }
        },
        importXcode: async (id: string, path: string) => {
            const target = session(id);
            target.xcode = null;
            const result = await runOperation(
                id,
                'xcode-import',
                () => useBackend().importXcode(id, path),
                {
                    started: 'Importing Xcode',
                    finished: (imported) =>
                        `Xcode expanded at ${imported.installedPath}. Activate it next.`,
                },
            );
            if (result) {
                target.xcodeImport = result;
                if (target.xcodeDownload?.path === path) {
                    target.xcodeDownload = null;
                }
            }
            return result;
        },
        activateXcode: async (id: string, password: string | null) => {
            const target = session(id);
            target.xcode = null;
            return runOperation(
                id,
                'xcode-activate',
                () => useBackend().activateXcode(id, password),
                {
                    started:
                        password === null
                            ? 'Waiting for Xcode activation in the guest Terminal'
                            : 'Activating Xcode over the bridge; the password is used for this session only',
                    finished: 'Xcode is active. The machine can build projects now.',
                },
            );
        },
        /**
         * `choice` is the scheme on a macOS machine and the application module on an Android one;
         * `nativeOnly` builds a LaraNative app without its web view.
         */
        approveWorkspace: (
            id: string,
            path: string,
            choice: string | null = null,
            nativeOnly = false,
        ) =>
            runOperation(
                id,
                'approve',
                () =>
                    androidMachine(id)
                        ? useBackend().approveAndroidWorkspace(id, path, choice, nativeOnly)
                        : useBackend().approveWorkspace(id, path, choice, nativeOnly),
                { finished: 'Project approved. Nothing has been copied yet.' },
            ),
        clearWorkspace: (id: string) =>
            runOperation(
                id,
                'clear-workspace',
                () =>
                    androidMachine(id)
                        ? useBackend().clearAndroidWorkspace(id)
                        : useBackend().clearWorkspace(id),
                { finished: 'Project approval removed. The host project was not modified.' },
            ),
        sync: async (id: string) => {
            const target = session(id);
            target.project = null;
            target.androidBuild = null;
            target.buildLog = [];
            const android = androidMachine(id);
            return runOperation(
                id,
                'sync',
                () =>
                    android
                        ? useBackend().syncAndroidWorkspace(id)
                        : useBackend().syncWorkspace(id),
                {
                    started: android
                        ? 'Synchronizing source into the container'
                        : 'Synchronizing source into the guest',
                    finished: (result) =>
                        `Synchronized ${result.sync.sourceFileCount} files into ${result.sync.guestPath}.`,
                },
            );
        },
        /** An Android machine's debug build: the counterpart of the unsigned test build. */
        debugBuild: async (
            id: string,
            allowHttp = false,
            version: ProjectVersionInput | null = null,
            liveReloadUrl: string | null = null,
        ) => {
            const target = session(id);
            return runOperation(
                id,
                'test-build',
                () => {
                    target.androidBuild = null;
                    target.buildLog = [];
                    return useBackend().runAndroidDebugBuild(id, allowHttp, version, liveReloadUrl);
                },
                {
                    started: 'Running the debug build',
                    finished: (result) =>
                        `Debug build succeeded: ${result.build.applicationId} ${result.build.versionName} (${result.build.versionCode}).`,
                },
            ).then((result) => {
                if (result) {
                    for (const line of result.build.outputTail) {
                        pushBounded(target.buildLog, { text: line }, LOG_LIMIT);
                    }
                }
                return result;
            });
        },
        signedRelease: async (
            id: string,
            envSetId: string | null,
            outputs: AndroidReleaseOutputs = 'both',
            version: ProjectVersionInput | null = null,
            architectures: AndroidArchitecture[] | null = null,
        ) => {
            const target = session(id);
            target.androidRelease = null;
            target.archiveLog = [];
            return runOperation(
                id,
                'release',
                () => useBackend().runAndroidRelease(id, envSetId, outputs, version, architectures),
                {
                    started: `Building the signed ${androidOutputLabel[outputs]}`,
                    finished: (result) =>
                        `Signed ${result.release.versionName} (${result.release.versionCode}) verified and retained.`,
                },
            ).then((result) => {
                if (result) {
                    for (const line of result.release.outputTail) {
                        pushBounded(target.archiveLog, { text: line }, LOG_LIMIT);
                    }
                }
                return result;
            });
        },
        revealDebugApk: async (id: string) => {
            const target = session(id);
            try {
                await useBackend().revealAndroidDebugApk(id);
            } catch (error) {
                target.error = describeError(error);
            }
        },
        /**
         * Lists what host ADB sees. The device step asks quietly every few seconds while it is
         * open, which leaves the controls alone and the Refresh button still; a refresh the
         * person asks for shows the spinner. One listing runs per machine at a time: a refresh
         * during a quiet probe waits for that probe's answer rather than racing it.
         */
        refreshAndroidDevices: async (id: string, options: { quiet?: boolean } = {}) => {
            const target = session(id);
            if (target.androidDevicesLoading || target.operation || target.view?.busyOperation)
                return;
            const inFlight = androidListings.get(id);
            if (inFlight) {
                if (options.quiet) return;
                target.androidDevicesLoading = true;
                try {
                    await inFlight;
                } finally {
                    target.androidDevicesLoading = false;
                }
                return;
            }
            if (!options.quiet) target.androidDevicesLoading = true;
            const listing = listAndroidDevices(target);
            androidListings.set(id, listing);
            try {
                await listing;
            } finally {
                androidListings.delete(id);
                if (!options.quiet) target.androidDevicesLoading = false;
            }
        },
        runAndroidDevice: async (id: string, input: AndroidDeviceRunInput): Promise<boolean> => {
            const target = session(id);
            const apk = androidDeviceApks(target.view?.android).find(
                (apk) => apk.value === input.kind,
            );
            let blocker: string | null = null;
            if (target.operation || target.view?.busyOperation || target.androidDevicesLoading)
                blocker = 'Wait for the current operation to finish.';
            else if (!apk || apk.artifact.sha256 !== input.expectedSha256)
                blocker = 'The retained APK changed. Review it before installing.';
            else if (
                !target.androidDevices?.available ||
                !target.androidDevices.devices.some(
                    (device) => device.serial === input.serial && device.state === 'device',
                )
            )
                blocker = 'Refresh devices and select an authorized phone or emulator first.';
            if (blocker) {
                target.error = blocker;
                return false;
            }
            const run: AndroidDeviceRun = {
                kind: input.kind,
                serial: input.serial,
                sha256: input.expectedSha256,
                status: 'installing',
                result: null,
                error: null,
            };
            target.androidDeviceRun = run;
            // A fresh session: the phases and the app log belong to this run alone.
            target.androidDevice = null;
            target.deviceLog = [];
            const result = await runOperation(
                id,
                'android-run-device',
                async () => {
                    const result = await useBackend().runAndroidDevice(id, input);
                    if (
                        result.run.sha256.toLowerCase() !== input.expectedSha256.toLowerCase() ||
                        result.run.serial !== input.serial ||
                        result.run.applicationId !== apk!.applicationId ||
                        !result.run.installed ||
                        !result.run.launched
                    )
                        throw new Error(
                            'The device did not confirm installation and launch. Check the phone before retrying.',
                        );
                    return result;
                },
                {
                    started: `Installing the retained ${input.kind} APK on ${input.serial}`,
                    finished: (result) =>
                        `${result.run.applicationId} ran on ${result.run.serial}; the log session ${
                            result.run.consoleEnd === 'stopped'
                                ? 'was stopped from here'
                                : result.run.consoleEnd === 'exited'
                                  ? 'ended when the app exited'
                                  : 'ended when the device disconnected'
                        }. The app stays installed.`,
                    stopped:
                        'Device installation stopped. Check the device before retrying; the app may already be installed.',
                },
            );
            if (result) {
                // Lines already streamed; the tail only fills a log that never saw them.
                if (target.deviceLog.length === 0) {
                    for (const line of result.run.consoleTail) {
                        pushBounded(target.deviceLog, { text: line }, LOG_LIMIT);
                    }
                }
            }
            if (
                target.androidDeviceRun?.sha256 === input.expectedSha256 &&
                target.androidDeviceRun.serial === input.serial &&
                androidDeviceApks(target.view?.android).some(
                    (apk) =>
                        apk.value === input.kind && apk.artifact.sha256 === input.expectedSha256,
                )
            ) {
                target.androidDeviceRun.status = result ? 'complete' : 'failed';
                target.androidDeviceRun.result = result?.run ?? null;
                target.androidDeviceRun.error = result
                    ? null
                    : (target.error ?? target.notice ?? 'Installation did not finish.');
            }
            return result !== null;
        },
        /** Removes the retained Android run and its diagnostic, as the iPhone's clear does. */
        clearAndroidDeviceRun: (id: string) =>
            runOperation(
                id,
                'clear-android-device-run',
                () => useBackend().clearAndroidDeviceRun(id),
                { finished: 'Last device run cleared.' },
            ).then((view) => {
                if (view) {
                    const target = session(id);
                    target.androidDeviceRun = null;
                    target.androidDevice = null;
                    target.deviceLog = [];
                }
                return view;
            }),
        loadGooglePlayConnection: async (id: string) => {
            const target = session(id);
            if (target.googlePlayConnectionLoading) return;
            target.googlePlayConnectionLoading = true;
            target.googlePlayConnectionError = null;
            try {
                target.googlePlayConnection = await useBackend().googlePlayConnection(id);
            } catch (error) {
                target.googlePlayConnection = null;
                target.googlePlayConnectionError = describeError(error);
            } finally {
                target.googlePlayConnectionLoading = false;
            }
        },
        configureGooglePlay: async (id: string, path: string) => {
            const target = session(id);
            if (
                target.googlePlayConnectionLoading ||
                target.operation ||
                target.view?.busyOperation
            )
                return;
            target.googlePlayConnectionLoading = true;
            target.googlePlayConnectionError = null;
            try {
                target.googlePlayConnection = await useBackend().configureGooglePlay(id, path);
            } catch (error) {
                target.googlePlayConnectionError = describeError(error);
            } finally {
                target.googlePlayConnectionLoading = false;
            }
        },
        disconnectGooglePlay: async (id: string) => {
            const target = session(id);
            if (
                target.googlePlayConnectionLoading ||
                target.operation ||
                target.view?.busyOperation
            )
                return;
            target.googlePlayConnectionLoading = true;
            target.googlePlayConnectionError = null;
            try {
                await useBackend().disconnectGooglePlay(id);
                target.googlePlayConnection = {
                    configured: false,
                    clientEmail: null,
                    projectId: null,
                };
            } catch (error) {
                target.googlePlayConnectionError = describeError(error);
            } finally {
                target.googlePlayConnectionLoading = false;
            }
        },
        /**
         * Asks the store what it holds. Not an operation: no lock, no busy state, only the
         * answer beside the build number.
         */
        checkStoreBuilds: async (id: string, version: string | null) => {
            const target = session(id);
            target.storeBuilds = {
                version: version ?? '',
                status: 'checking',
                result: null,
                error: null,
            };
            try {
                const result = await useBackend().checkStoreBuilds(id, version);
                target.storeBuilds = {
                    version: result.version,
                    status: 'done',
                    result,
                    error: null,
                };
            } catch (error) {
                target.storeBuilds = {
                    version: version ?? '',
                    status: 'failed',
                    result: null,
                    error: describeError(error),
                };
            }
        },
        uploadGooglePlay: async (id: string): Promise<boolean> => {
            const target = session(id);
            const blocker = googlePlayUploadBlocker(
                target.view,
                !!target.googlePlayConnection?.configured,
                !!target.operation || target.googlePlayConnectionLoading,
            );
            if (blocker) {
                target.error = blocker;
                return false;
            }
            const sha256 = target.view!.android!.release!.aab!.sha256;
            target.googlePlayUpload = { sha256, status: 'uploading', result: null, error: null };
            const result = await runOperation(
                id,
                'upload-google-play',
                async () => {
                    const result = await useBackend().uploadGooglePlay(id, sha256);
                    if (
                        result.sha256.toLowerCase() !== sha256.toLowerCase() ||
                        result.status !== 'draft'
                    )
                        throw new Error(
                            'Google Play did not confirm this AAB as a draft. Check Play Console before retrying.',
                        );
                    return result;
                },
                {
                    started:
                        'Uploading the retained AAB to Google Play internal testing as a draft',
                    finished:
                        'Uploaded a draft to internal testing. Complete rollout in Play Console.',
                    stopped:
                        'Upload stopped. Check Play Console before retrying; Google may already have received the build.',
                },
            );
            if (
                target.googlePlayUpload?.sha256 === sha256 &&
                target.view?.android?.release?.aab?.sha256 === sha256
            ) {
                target.googlePlayUpload.status = result ? 'uploaded' : 'failed';
                target.googlePlayUpload.result = result;
                target.googlePlayUpload.error = result
                    ? null
                    : (target.error ?? target.notice ?? 'Upload did not finish.');
            }
            return result !== null;
        },
        revealRelease: async (id: string) => {
            const target = session(id);
            try {
                await useBackend().revealAndroidRelease(id);
            } catch (error) {
                target.error = describeError(error);
            }
        },
        clearRelease: (id: string) =>
            runOperation(id, 'clear-release', () => useBackend().clearAndroidRelease(id), {
                finished: 'Retained artifacts removed.',
            }),
        testBuild: async (
            id: string,
            buildTarget: UnsignedBuildTarget = 'device_sdk',
            version: ProjectVersionInput | null = null,
        ) => {
            const target = session(id);
            target.project = null;
            target.lockAdoption = null;
            return runOperation(
                id,
                'test-build',
                () => useBackend().runSmokeBuild(id, buildTarget, version),
                {
                    started: 'Running the unsigned test build',
                    finished: (result) =>
                        result.build.nativeLockfileUpdated
                            ? `Unsigned build succeeded with Xcode ${result.build.xcodeVersion}. The guest refreshed Podfile.lock; review it before a signed build.`
                            : `Unsigned build succeeded with Xcode ${result.build.xcodeVersion}.`,
                },
            ).then((result) => {
                if (result) {
                    for (const line of result.build.outputTail) {
                        pushBounded(target.buildLog, { text: line }, LOG_LIMIT);
                    }
                }
                return result;
            });
        },
        provisionSigning: async (id: string) => {
            const target = session(id);
            target.signing = null;
            return runOperation(id, 'provision', () => useBackend().provisionSigning(id), {
                started: 'Provisioning signing into the guest keychain',
                finished: 'Signing provisioned and verified with a real code-sign probe.',
            });
        },
        attachSigningKit: (id: string, kitId: string | null) =>
            runOperation(id, 'attach-kit', () => useBackend().attachSigningKit(id, kitId), {
                finished: kitId
                    ? 'Signing credentials attached to this machine.'
                    : 'Signing credentials detached from this machine.',
            }),
        cancelOperation: async (id: string) => {
            const target = session(id);
            if (target.operation === null || target.cancelling) {
                return;
            }
            target.cancelling = true;
            try {
                await useBackend().cancelMachineOperation(id);
            } catch (error) {
                target.cancelling = false;
                target.error = describeError(error);
            }
        },
        loadOptimizations: async (id: string) => {
            const target = session(id);
            target.optimizationsLoading = true;
            try {
                target.optimizations = await useBackend().listGuestOptimizations(id);
            } catch (error) {
                target.error = describeError(error);
            } finally {
                target.optimizationsLoading = false;
            }
        },
        applyOptimization: async (id: string, optimizationId: string, title: string) => {
            const target = session(id);
            const result = await runOperation(
                id,
                'optimize',
                async () => {
                    target.optimizations = await useBackend().applyGuestOptimization(
                        id,
                        optimizationId,
                    );
                    return undefined;
                },
                {
                    started: `Applying ${title}`,
                    finished: `${title} applied to the guest.`,
                },
            );
            return result !== null;
        },
        attachEnvSet: (id: string, setId: string | null) =>
            runOperation(id, 'attach-env', () => useBackend().attachEnvSet(id, setId), {
                finished: setId
                    ? 'Environment attached. It is written into the guest at the next sync.'
                    : 'Environment detached. The next sync runs without it.',
            }),
        clearGuestSigning: (id: string) =>
            runOperation(id, 'clear-signing', () => useBackend().clearGuestSigning(id), {
                finished: 'Guest keychain and installed profiles removed.',
            }),
        signedArchive: async (
            id: string,
            envSetId: string | null,
            version: ProjectVersionInput | null = null,
        ) => {
            const target = session(id);
            target.archive = null;
            target.archiveLog = [];
            return runOperation(
                id,
                'archive',
                () => useBackend().runSignedArchive(id, envSetId, version),
                {
                    started: 'Building the signed Release archive and IPA',
                    finished: (result) =>
                        `Signed ${result.archive.marketingVersion} (${result.archive.buildNumber}) exported and verified.`,
                },
            ).then((result) => {
                if (result) {
                    for (const line of result.archive.outputTail) {
                        pushBounded(target.archiveLog, { text: line }, LOG_LIMIT);
                    }
                }
                return result;
            });
        },
        uploadAppleArchive: async (id: string): Promise<boolean> => {
            const target = session(id);
            const blocker = appleUploadBlocker(target.view, target.operation !== null);
            if (blocker) {
                target.error = blocker.message;
                return false;
            }
            const sha256 = target.view!.archive!.ipa.sha256;
            target.archiveUpload = { sha256, status: 'uploading', error: null };
            const result = await runOperation(
                id,
                'upload-archive',
                async () => {
                    await useBackend().uploadAppleArchive(id, sha256);
                    return undefined;
                },
                {
                    started: 'Uploading the retained App Store IPA with Transporter',
                    stopped:
                        'Upload stopped. Check App Store Connect before retrying; Apple may already have received the build.',
                },
            );
            // A refresh or rebuild may have replaced the artifact while this request ran.
            if (
                target.view?.archive?.ipa.sha256 === sha256 &&
                target.archiveUpload?.sha256 === sha256
            ) {
                target.archiveUpload.status = result === null ? 'failed' : 'uploaded';
                target.archiveUpload.error =
                    result === null
                        ? (target.error ?? target.notice ?? 'Upload did not finish.')
                        : null;
            }
            if (result !== null) {
                note(
                    target,
                    'Uploaded the retained IPA to App Store Connect. Apple still needs to process the build.',
                    'success',
                );
            }
            return result !== null;
        },
        installTransporter: async (id: string): Promise<boolean> => {
            const target = session(id);
            const result = await runOperation(
                id,
                'install-transporter',
                () => useBackend().installGuestTransporter(id),
                {
                    started: "Installing Apple's Transporter in the macOS machine",
                    finished: 'Transporter installed. The retained IPA can be uploaded.',
                },
            );
            // The install is the answer to an upload that found no Transporter; that failure
            // no longer describes the machine.
            if (result !== null && target.archiveUpload?.status === 'failed') {
                target.archiveUpload = null;
            }
            return result !== null;
        },
        revealArchive: async (id: string) => {
            const target = session(id);
            try {
                await useBackend().revealArchive(id);
            } catch (error) {
                target.error = describeError(error);
            }
        },
        clearArchive: (id: string) =>
            runOperation(id, 'clear-archive', () => useBackend().clearArchive(id), {
                finished: 'Retained artifacts removed.',
            }),
        discardContainer: (id: string) =>
            runOperation(id, 'discard', () => useBackend().discardMachineContainer(id), {
                finished: 'Container discarded. The next start creates a fresh macOS disk.',
            }),
        installUsbRule: (id: string) =>
            runOperation(
                id,
                'usb-rule',
                async () => {
                    await useBackend().installUsbReleaseRule();
                    return useBackend().getMachine(id);
                },
                {
                    started:
                        'Installing the USB release rule; a system prompt asks for authorization',
                    finished:
                        'USB release rule installed. Unplug the iPhone and plug it in again so it applies.',
                },
            ),
        removeUsbRule: (id: string) =>
            runOperation(
                id,
                'usb-rule',
                async () => {
                    await useBackend().removeUsbReleaseRule();
                    return useBackend().getMachine(id);
                },
                {
                    finished:
                        'USB release rule removed. usbmuxd handles iPhones on this host again.',
                },
            ),
        migrateForUsb: async (id: string) => {
            session(id).usbMigration = null;
            return runOperation(id, 'usb-migrate', () => useBackend().migrateMachineForUsb(id), {
                started: 'Moving the macOS disk to this host and recreating the container',
                finished:
                    'USB access enabled. The machine restarted from its disk on this host with its identity and signing intact.',
            });
        },
        attachUsb: (id: string, bus: number, port: string) => {
            session(id).usbAttach = null;
            return runOperation(
                id,
                'usb-attach',
                () => useBackend().attachUsbDevice(id, bus, port),
                {
                    started: 'Passing the iPhone into the guest',
                    finished: (view) =>
                        view.usb.attached?.enumerated
                            ? 'iPhone attached.'
                            : 'The port is handed to the guest, but the phone has not shown up in it yet.',
                },
            );
        },
        /**
         * Rebuilds the container from the machine's profile so it picks up the phone's USB
         * controller; macOS restarts once and the disk is kept.
         */
        rebuildContainer: async (id: string) => {
            session(id).rebuild = null;
            return runOperation(id, 'usb-rebuild', () => useBackend().rebuildMachineContainer(id), {
                started: 'Rebuilding the container with the phone controller',
                finished: 'Rebuilt. The machine is starting; attach the phone once it is up.',
            });
        },
        detachUsb: (id: string) =>
            runOperation(id, 'usb-detach', () => useBackend().detachUsbDevice(id), {
                finished:
                    'iPhone returned to this host. Unplug it and plug it in again before attaching it to this machine again.',
            }),
        /** Runs the CoreDevice pairing; the phone shows Trust if it has not yet, so this waits. */
        pairDevice: (id: string, udid: string) =>
            runOperation(id, 'device-pair', () => useBackend().pairGuestDevice(id, udid), {
                started: 'Pairing with the phone; tap Trust on it when it asks',
                finished: 'Paired. The guest can now install and launch on the phone.',
            }),
        /** A probe like refreshMachine, not an operation: the drawer and rows do not react. */
        refreshDevices: async (id: string) => {
            const target = session(id);
            if (target.operation !== null || target.refreshing) {
                return;
            }
            target.refreshing = true;
            try {
                applyView(target, await useBackend().listGuestDevices(id));
                target.error = null;
            } catch (error) {
                target.error = describeError(error);
            } finally {
                target.refreshing = false;
            }
        },
        prepareDeviceSigning: async (id: string, udid: string, deviceName: string) => {
            const target = session(id);
            target.deviceSigning = null;
            target.signing = null;
            return runOperation(
                id,
                'device-signing',
                () => useBackend().prepareAppleDeviceSigning(id, udid, deviceName),
                {
                    started:
                        'Registering the iPhone at Apple and provisioning a development identity',
                    finished: (result) =>
                        `${deviceName} is registered and signed for. ${
                            result.profileCreated
                                ? 'A development profile was created.'
                                : 'An existing development profile lists it.'
                        }`,
                },
            );
        },
        runOnDevice: async (
            id: string,
            udid: string,
            envSetId: string | null = null,
            version: ProjectVersionInput | null = null,
            liveReloadUrl: string | null = null,
        ) => {
            const target = session(id);
            if (liveReloadUrl !== null) {
                const issue = liveReloadUrlIssue(liveReloadUrl, 'ios');
                if (issue) {
                    target.error = issue;
                    return null;
                }
                if (target.view?.appleWorkspace?.layout.kind !== 'capacitor') {
                    target.error = 'Live reload requires a Capacitor project.';
                    return null;
                }
            }
            const serverUrl = liveReloadUrl?.trim() ?? null;
            return runOperation(
                id,
                'run-device',
                () => {
                    target.device = null;
                    target.deviceLog = [];
                    target.deviceLiveReloadUrl = serverUrl;
                    return useBackend().runAppleDeviceBuild(id, udid, envSetId, version, serverUrl);
                },
                {
                    started: 'Building the Debug configuration for the iPhone',
                    finished: (result) =>
                        `${result.run.marketingVersion} (${result.run.buildNumber}) ran on ${result.run.device.name}.`,
                    stopped:
                        'Stopped. The app stays installed on the iPhone and the run is retained.',
                },
            ).then((result) => {
                // Lines already streamed; the tail only fills a log that never saw them.
                if (result && target.deviceLog.length === 0) {
                    for (const line of result.run.consoleTail) {
                        pushBounded(target.deviceLog, { text: line }, LOG_LIMIT);
                    }
                }
                return result;
            });
        },
        /**
         * Copies the Podfile.lock CocoaPods wrote in the guest into the approved project and
         * lifts the archive's drift block; the guest already compiled with exactly that lock.
         */
        adoptGuestLock: (id: string) =>
            runOperation(id, 'adopt-lock', () => useBackend().adoptGuestPodfileLock(id), {
                started: 'Reading the Podfile.lock the guest resolved',
                finished: (result) =>
                    result.changes.identical
                        ? 'The project already held the guest’s Podfile.lock; the block is lifted.'
                        : `Adopted the guest’s Podfile.lock into the project: ${result.changes.pods.length} pod${result.changes.pods.length === 1 ? '' : 's'} repinned. Commit it in the project.`,
            }).then((result) => {
                if (result) {
                    session(id).lockAdoption = result;
                }
                return result;
            }),
        /**
         * Opens Safari in the guest with its Develop menu; the caller shows what to click. Not an
         * operation: it runs beside a streaming device run, which is when it is wanted, so the
         * caller holds its own in-flight and error state. Throws with the reason.
         */
        openSafariInspector: async (id: string): Promise<SafariInspectorResult> => {
            const target = session(id);
            const result = await useBackend().openSafariWebInspector(id);
            applyView(target, result.view);
            note(
                target,
                result.inspector.developMenuEnabled
                    ? 'Safari is open in the guest console with its Develop menu on.'
                    : 'Safari is open in the guest console; turn its Develop menu on in Safari › Settings › Advanced.',
                'success',
            );
            return result.inspector;
        },
        /** Opens the machine's screen when its provider serves one as a web page. */
        openMachineScreen: async (id: string): Promise<void> => {
            const target = session(id);
            const view = target.view;
            if (!view?.displayUrl) {
                return;
            }
            try {
                await useBackend().openMachineScreen(id, view.displayUrl, view.profile.name);
            } catch (caught) {
                target.error = caught instanceof Error ? caught.message : String(caught);
            }
        },
        clearDeviceRun: (id: string) =>
            runOperation(id, 'clear-device-run', () => useBackend().clearAppleDeviceRun(id), {
                finished: 'Last device run cleared.',
            }),
        clearDeviceLog(id: string): void {
            session(id).deviceLog = [];
        },
        clearMessages(id: string): void {
            const target = session(id);
            target.error = null;
            target.notice = null;
        },
        clearBuildLog(id: string): void {
            session(id).buildLog = [];
        },
        clearArchiveLog(id: string): void {
            session(id).archiveLog = [];
        },
        clearActivity(id: string): void {
            session(id).activity = [];
        },
        consumeDrop(): string[] | null {
            const drop = state.lastDrop;
            state.lastDrop = null;
            return drop?.paths ?? null;
        },
    };
}
