export function inTimeOrder<T extends { at?: string | null }>(entries: T[]): T[];
