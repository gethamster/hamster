import { useState, type FormEvent } from 'react'
import { Button } from '../components/ui/button'
import { Input } from '../components/ui/input'
import { Field } from '../admin/AdminControls'
import { localCredentials, localPassword, localSetup } from './local-auth.mjs'

export function LocalSignIn({ setupRequired, singleAccount = false, onAuthenticated }: {
  setupRequired: boolean
  singleAccount?: boolean
  onAuthenticated: () => Promise<void>
}) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const form = event.currentTarget
    setError('')
    setBusy(true)
    try {
      const data = new FormData(form)
      const body = setupRequired ? localSetup(data) : singleAccount ? localPassword(data) : localCredentials(data)
      const response = await fetch(setupRequired ? '/auth/local/setup' : '/auth/local/login', {
        method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      })
      if (!response.ok) {
        const failure = await response.json().catch(() => ({}))
        throw new Error(typeof failure.error === 'string' ? failure.error : 'Could not sign in locally. Try again.')
      }
      form.reset()
      await onAuthenticated()
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : 'Could not sign in locally. Try again.')
    } finally { setBusy(false) }
  }
  return <form className="grid w-full gap-4" onSubmit={event => void submit(event)} aria-label={setupRequired ? 'Set up local account' : 'Local sign-in'}>
    <fieldset disabled={busy} className="grid min-w-0 gap-4">
      {setupRequired && <>
        <Field label="Setup code"><Input name="setupToken" type="password" autoComplete="off" required /></Field>
        <Field label="Name"><Input name="name" autoComplete="name" maxLength={200} required /></Field>
      </>}
      {(setupRequired || !singleAccount) && <Field label="Username"><Input name="username" autoComplete="username" minLength={3} maxLength={64} pattern="[a-zA-Z0-9][a-zA-Z0-9._\-]{2,63}" autoCapitalize="none" spellCheck={false} required /></Field>}
      <Field label="Password"><Input name="password" type="password" autoComplete={setupRequired ? 'new-password' : 'current-password'} minLength={12} maxLength={1024} required /></Field>
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      <Button type="submit">{busy ? (setupRequired ? 'Creating account…' : 'Signing in…') : (setupRequired ? 'Create local account' : 'Sign in locally')}</Button>
    </fieldset>
  </form>
}
