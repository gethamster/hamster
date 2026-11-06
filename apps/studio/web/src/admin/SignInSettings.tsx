import type { FormEvent } from 'react';
import { request } from '@/api';
import { Reauthenticate } from '@/auth/Reauthenticate';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { SettingsRow, SettingsStatus } from '@/components/SettingsSection';
import { DividedList } from '@/components/DividedList';
import { LoadingPulse } from '@/components/LoadingPulse';
import { Field, FormSection } from './AdminControls';
import { useIdentitySettings } from './useIdentitySettings';

export function SignInSettings({ orgId }: { orgId: string }) {
  const { base, data, error, notice, busy, reauthenticate, act, refresh, setNotice, alive } = useIdentitySettings(orgId);
  function addProvider(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);
    void act(async () => {
      await request(`${base}/providers`, { method: 'POST', body: JSON.stringify(Object.fromEntries(['name', 'issuer', 'clientId', 'clientSecret'].map(key => [key, values.get(key)]))) });
      if (alive.current) { form.reset(); setNotice('Single sign-on provider added.'); }
    });
  }
  return <section className="grid w-full min-w-0 gap-6">
    <PanelContentHeader title="Sign-in" />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {reauthenticate && <Reauthenticate />}
    {!data && !error && <LoadingPulse label="Loading sign-in settings…" />}
    {!data && error && <Button variant="secondary" className="justify-self-start" onClick={() => void act(refresh)}>Try again</Button>}
    {data && <>
      <p className="break-all text-sm text-muted-foreground">Identity provider: {data.issuer}</p>
      <section className="grid gap-3" aria-labelledby="identity-providers-heading"><h3 id="identity-providers-heading" className="text-sm font-medium">Single sign-on providers</h3>
        {!data.providers.length && <SettingsStatus label="No single sign-on providers configured" />}
        <DividedList as="div" card>{data.providers.map(provider => <SettingsRow key={provider.id} label={provider.name} />)}</DividedList>
      </section>
      {data.capabilities?.manageIdentity && <FormSection label="Add single sign-on provider" onSubmit={addProvider} aria-label="Add single sign-on provider">
        <fieldset disabled={busy} className="grid min-w-0 gap-3">
          <Field label="Name"><Input name="name" maxLength={200} required /></Field>
          <Field label="OIDC issuer"><Input name="issuer" type="url" placeholder="https://identity.example.com" required /></Field>
          <Field label="OIDC client ID"><Input name="clientId" autoComplete="off" required /></Field>
          <Field label="OIDC client secret"><Input name="clientSecret" type="password" autoComplete="off" required /></Field>
          <Button type="submit" className="justify-self-start">Add provider</Button>
        </fieldset>
      </FormSection>}
    </>}
  </section>;
}
