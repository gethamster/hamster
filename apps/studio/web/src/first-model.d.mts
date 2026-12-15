import type { ModelSettings, ModelSettingsConnection } from './model-settings';
export function usableModelConnection(connection: ModelSettingsConnection): boolean;
export function needsModelChoice(settings: ModelSettings | undefined | null): boolean;
export function chiefModelChosen(settings: ModelSettings | undefined | null): boolean;
export const LATER: string;
export function noModelNoticeMessage(role: 'admin' | 'member', administrators?: string[]): string;
export function skippedModelChoice(userId: string, scope?: unknown): boolean;
export function skipModelChoice(userId: string, scope?: unknown): void;
