import { useId, useState, type FormEvent } from 'react';
import { request } from '@/api';
import { Reauthenticate } from '@/auth/Reauthenticate';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PanelAddAction } from '@/components/PanelAddAction';
import { CopyValue } from '@/components/CopyValue';
import { SettingsActions, SettingsRow, SettingsSection, SettingsStatus } from '@/components/SettingsSection';
import { DividedList } from '@/components/DividedList';
import { LoadingPulse } from '@/components/LoadingPulse';
import { Field, formClass } from './AdminControls';
import { useIdentitySettings } from './useIdentitySettings';

export function SignInSettings({ orgId }: { orgId: string }) {
  const { base, data, error, refused, busy, reauthenticate, act, retry, alive } = useIdentitySettings(orgId);
  const [adding, setAdding] = useState(false);
  const [formError, setFormError] = useState('');
  const formErrorId = useId();
  function addProvider(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);
    setFormError('');
    void act(async () => {
      await request(`${base}/providers`, { method: 'POST', body: JSON.stringify(Object.fromEntries(['name', 'issuer', 'clientId', 'clientSecret'].map(key => [key, values.get(key)]))) });
      if (alive.current) { form.reset(); setAdding(false); }
    }, { onFormError: setFormError });
  }
  return <section className="grid w-full min-w-0 gap-5">
    <PanelContentHeader title="Sign-in" actions={data?.capabilities?.manageIdentity && <PanelAddAction label="Add provider" open={adding} disabled={busy} onToggle={() => { setAdding(!adding); setFormError(''); }} />} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {reauthenticate && <Reauthenticate />}
    {!data && !error && <LoadingPulse label="Loading sign-in settings…" />}
    {!data && error && !refused && <Button variant="secondary" className="justify-self-start" onClick={retry}>Try again</Button>}
    {data && <>
      {adding && data.capabilities?.manageIdentity && <form className={formClass} onSubmit={addProvider} aria-label="Add single sign-on provider" aria-describedby={formError ? formErrorId : undefined}>
        <fieldset disabled={busy} className="grid min-w-0 gap-3">
          <Field label="Name"><Input name="name" maxLength={200} required /></Field>
          <Field label="OIDC issuer"><Input name="issuer" type="url" placeholder="https://identity.example.com" required /></Field>
          <Field label="OIDC client ID"><Input name="clientId" autoComplete="off" required /></Field>
          <Field label="OIDC client secret"><Input name="clientSecret" type="password" autoComplete="off" required /></Field>
          {formError && <p id={formErrorId} role="alert" className="text-sm text-destructive">{formError}</p>}
          <SettingsActions busy={busy} submitLabel="Add provider" />
        </fieldset>
      </form>}
      {(data.providers.length > 0 || !adding) && <SettingsSection label="Configured single sign-on" description={data.providers.length ? "Shown as options on the sign-in screen." : undefined}>
        {!adding && !data.providers.length && <SettingsStatus label="No single sign-on providers configured" />}
        <DividedList as="div" card>{data.providers.map(provider => <SettingsRow key={provider.id} label={provider.name} />)}</DividedList>
      </SettingsSection>}
      <SettingsSection><DividedList as="div" card><SettingsRow label="Issuer" control={<CopyValue value={data.issuer} label="Issuer" toastId="identity:copy-issuer" />} /></DividedList></SettingsSection>
    </>}
  </section>;
}
