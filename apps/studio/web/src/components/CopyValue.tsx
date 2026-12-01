import { useEffect, useState } from 'react';
import { Check, Copy } from 'lucide-react';
import { Button } from './ui/button';
import { runAction } from '../run-action';
import { PRODUCT_NAME } from '../product-name.mjs';

/**
 * A value in monospace that copies on click. A `secret` shows dots until a copy fails, and then
 * shows itself so the person can select it.
 */
export function CopyValue({ value, label, secret = false, disabled = false, toastId, displayValue, onCopy }: {
  value: string; label: string; secret?: boolean; disabled?: boolean; toastId: string;
  /** A copy command beside an already visible preview can name its action instead of repeating the value. */
  displayValue?: string;
  onCopy?: () => void;
}) {
  const [copied, setCopied] = useState(false);
  const [shown, setShown] = useState(!secret);
  const [fallback, setFallback] = useState(false);
  useEffect(() => { setCopied(false); setShown(!secret); setFallback(false); }, [value, secret]);
  useEffect(() => { if (!copied) return; const timer = window.setTimeout(() => setCopied(false), 1800); return () => window.clearTimeout(timer); }, [copied]);
  async function copy() {
    const outcome = await runAction(() => navigator.clipboard.writeText(value), {
      toastId,
      describe: () => { setShown(true); setFallback(true); return `${PRODUCT_NAME} cannot copy the ${label.toLowerCase()}. Select it and copy it.`; },
    });
    if (outcome === 'ok') { setCopied(true); onCopy?.(); }
  }
  return <><Button variant="outline" size="sm" className="w-fit min-w-0 max-w-full justify-start gap-2" disabled={disabled}
    aria-label={copied ? `${label} copied` : `Copy ${label.toLowerCase()}`} title={copied ? 'Copied' : `Copy ${label.toLowerCase()}`} onClick={() => void copy()}>
    {displayValue ? <span>{copied ? 'Copied' : displayValue}</span> : <code className="min-w-0 truncate select-all font-mono">{shown ? value : '•'.repeat(32)}</code>}
    {copied ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
  </Button>{fallback && <code tabIndex={0} aria-label={label} className="block max-w-full whitespace-pre-wrap break-all rounded-lg border p-3 text-xs select-all">{value}</code>}</>;
}
