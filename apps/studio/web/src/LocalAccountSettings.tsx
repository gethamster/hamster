import { useEffect, useState, type FormEvent } from 'react'
import { request } from './api'
import { Field, FormActions } from './admin/AdminControls'
import { Input } from './components/ui/input'
import { PanelContentHeader } from './components/PanelContentHeader'
import { Button } from './components/ui/button'
import { useAuth } from './auth/AuthBoundary'
import { localAccountUpdate } from './auth/local-auth.mjs'

type LocalAccount = { configured: boolean; username?: string }
async function readAccount(): Promise<LocalAccount> {
  const value = await request<LocalAccount>('/auth/local/account')
  if (typeof value.configured !== 'boolean') throw new Error('Could not load local sign-in settings.')
  return value
}
export function LocalAccountSettings() {
  const { refresh } = useAuth()
  const [account, setAccount] = useState<LocalAccount | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [saved, setSaved] = useState(false)
  const [reload, setReload] = useState(0)
  useEffect(() => {
    let current = true
    readAccount().then(value => { if (current) { setAccount(value); setError('') } })
      .catch(failure => { if (current) setError(failure instanceof Error ? failure.message : 'Could not load local sign-in settings.') })
    return () => { current = false }
  }, [reload])
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!account) return
    const form = event.currentTarget
    setBusy(true)
    setError('')
    setSaved(false)
    try {
      const body = localAccountUpdate(new FormData(form), account.configured)
      await request('/auth/local/account', { method: 'PUT', body: JSON.stringify(body) })
      form.reset()
      setAccount(await readAccount())
      await refresh()
      setSaved(true)
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : 'Could not save local sign-in settings.')
    } finally { setBusy(false) }
  }
  return <>
    <PanelContentHeader title="Local password" />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!account && !error && <p role="status" className="text-sm text-muted-foreground">Loading…</p>}
    {!account && error && <Button variant="ghost" onClick={() => setReload(value => value + 1)}>Try again</Button>}
    {account && <form key={`${account.configured}:${account.username || ''}`} className="grid w-full max-w-sm gap-4" onChange={() => setSaved(false)} onSubmit={event => void submit(event)} aria-label="Local sign-in settings">
      <fieldset disabled={busy} className="grid min-w-0 gap-4">
        {account.configured && <Field label="Current password"><Input name="currentPassword" type="password" autoComplete="current-password" maxLength={1024} required /></Field>}
        <Field label={account.configured ? 'New password' : 'Password'}><Input name="password" type="password" autoComplete="new-password" minLength={12} maxLength={1024} required /></Field>
        <FormActions busy={busy} label={account.configured ? 'Save password' : 'Add password'} />
      </fieldset>
      {saved && <p role="status" className="text-sm">Password saved.</p>}
    </form>}
  </>
}
