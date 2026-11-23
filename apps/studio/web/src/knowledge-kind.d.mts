export type KnowledgeKind = 'lesson' | 'result' | 'concern' | 'decision' | 'scope' | 'method' | 'term' | 'feature' | 'reference' | 'note' | 'document';
export function knowledgeKind(content: string | null | undefined, path: string | null | undefined): KnowledgeKind;
export function kindLabel(kind: KnowledgeKind): string;
export function kindWithArticle(kind: KnowledgeKind): string;
