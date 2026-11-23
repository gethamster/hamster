import { useEffect, useState } from 'react';
import { Check, Copy } from 'lucide-react';
import { Button } from './ui/button';
import { runAction } from '../run-action';

/**
 * A value in monospace that copies on click. A `secret` shows dots until a copy fails, and then
 * shows itself so the person can select it.
 */
export function CopyValue({ value, label, secret = false, disabled = false, toastId }: {
  value: string; label: string; secret?: boolean; disabled?: boolean; toastId: string;
}) {
  const [copied, setCopied] = useState(false);
  const [shown, setShown] = useState(!secret);
  useEffect(() => { if (!copied) return; const timer = window.setTimeout(() => setCopied(false), 1800); return () => window.clearTimeout(timer); }, [copied]);
  async function copy() {
    const outcome = await runAction(() => navigator.clipboard.writeText(value), {
      toastId,
      describe: () => { setShown(true); return `Studio cannot copy the ${label.toLowerCase()}. Select it and copy it.`; },
    });
    if (outcome === 'ok') setCopied(true);
  }
  return <Button variant="outline" size="sm" className="max-w-full justify-start gap-2 font-mono" disabled={disabled}
    aria-label={copied ? `${label} copied` : `Copy ${label.toLowerCase()}`} title={copied ? 'Copied' : `Copy ${label.toLowerCase()}`} onClick={() => void copy()}>
    <code className="min-w-0 truncate select-all">{shown ? value : '•'.repeat(32)}</code>
    {copied ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
  </Button>;
}
