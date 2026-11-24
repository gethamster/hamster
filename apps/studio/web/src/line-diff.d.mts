export function lineDiff(before: string, after: string): { kind: "same" | "add" | "del"; text: string }[];
