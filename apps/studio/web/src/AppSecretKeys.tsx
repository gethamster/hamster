import { useEffect, useState } from "react";
import { request } from "./api";
import { DividedList } from "./components/DividedList";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { LoadingPulse } from "./components/LoadingPulse";
import { SettingsNote, SettingsRow, SettingsSection, SettingsStatus } from "./components/SettingsSection";
import { userMessage } from "./api-errors.mjs";

type KeyRow = { keyId: string; secrets: number; current: boolean; present: boolean };
type Report = { configured: boolean; currentKeyId: string | null; problem: string | null; keys: KeyRow[] };

function describe(row: KeyRow) {
  const count = `${row.secrets} ${row.secrets === 1 ? "secret" : "secrets"}`;
  if (!row.present) return `${count}. This install does not have this key, so these secrets cannot be read. Put the key back, or enter the secrets again.`;
  if (row.current) return `${count}. New secrets are encrypted with this key.`;
  return row.secrets === 0 ? `${count}. No secret uses this key, so you can remove it.` : `${count}. Studio re-encrypts these with the current key after a restart.`;
}

/** Settings → Instance → Secrets: how many app secrets each encryption key holds, from the key ID column only. */
export function AppSecretKeys() {
  const [report, setReport] = useState<Report | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    let live = true;
    request<Report>("/api/v1/admin/secret-keys")
      .then(value => { if (live) setReport(value); })
      .catch(failure => { if (live) setError(userMessage(failure)); });
    return () => { live = false; };
  }, []);
  return <>
    <PanelContentHeader title="Secrets" />
    {error ? <SettingsStatus label="Secret storage could not be read" description={error} />
      : !report ? <LoadingPulse label="Loading secret storage" />
      : <SettingsSection label="Encryption keys" description="Secrets people save in the app (Slack, project secrets, provider keys and Git export tokens) are encrypted in this install's database. Back up the key file with the install: without it, people must enter their secrets again.">
        {report.problem && <SettingsNote className="text-destructive">{report.problem}</SettingsNote>}
        {!report.configured && !report.problem && <SettingsNote>This install has no encryption key, so secrets cannot be saved. Run the installer's refresh, or set STUDIO_SECRETS_KEYS, then restart.</SettingsNote>}
        {report.keys.length > 0 && <DividedList card>
          {report.keys.map(row => <SettingsRow key={row.keyId} label={<span className="font-mono">{row.keyId}{row.current ? " (current)" : ""}</span>} description={describe(row)} />)}
        </DividedList>}
      </SettingsSection>}
  </>;
}
