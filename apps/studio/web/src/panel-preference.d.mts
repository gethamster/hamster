export function readPanelOpen(storage: Pick<Storage, "getItem"> | undefined, userId: string | undefined): boolean | null;
export function writePanelOpen(storage: Pick<Storage, "setItem"> | undefined, userId: string | undefined, open: boolean): void;
