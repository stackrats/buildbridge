// Which processors a LaraNative release is built for. Its Rust is compiled once for each, so
// every one asked for adds minutes to the build and megabytes to the APK. Other projects leave
// this to their own Gradle scripts.
import type { AndroidArchitecture, ProjectLayout } from '../types/backend';

export type AndroidProcessors = 'phones' | 'older-phones' | 'emulators' | 'all';

export const androidProcessorOptions = [
    { value: 'phones', label: 'Current phones', description: '64-bit ARM (arm64)' },
    {
        value: 'older-phones',
        label: 'Current and older phones',
        description: '64-bit and 32-bit ARM',
    },
    {
        value: 'emulators',
        label: 'Phones and emulators',
        description: '64-bit ARM and Intel, for emulators and Chromebooks',
    },
    { value: 'all', label: 'Every processor', description: '64-bit and 32-bit ARM and Intel' },
] satisfies Array<{ value: AndroidProcessors; label: string; description: string }>;

const architectures: Record<AndroidProcessors, AndroidArchitecture[]> = {
    phones: ['aarch64'],
    'older-phones': ['aarch64', 'armv7'],
    emulators: ['aarch64', 'x86_64'],
    all: ['aarch64', 'armv7', 'x86_64', 'i686'],
};

/** What a release of this project asks for; null for one whose Gradle scripts decide. */
export function releaseArchitectures(
    layout: ProjectLayout | null | undefined,
    processors: AndroidProcessors = 'phones',
): AndroidArchitecture[] | null {
    return layout?.kind === 'lara-native' ? architectures[processors] : null;
}
