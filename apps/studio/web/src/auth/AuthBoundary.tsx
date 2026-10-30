import { createContext, useCallback, useContext, useEffect, useRef, useState, Fragment, type ReactNode } from 'react'
import { Button } from '../components/ui/button'
import { setApiSession, type Session } from '../api'
import { LocalSignIn } from './LocalSignIn'
import { loginConfiguration } from './local-auth.mjs'
export type { Session } from '../api'

type LoginConfiguration = {
  mode: string
  providers: { id: string; name: string }[]
  local: { enabled: boolean; setupRequired: boolean; singleAccount: boolean }
}
type AuthContextValue = { session: Session; localEnabled: boolean; refresh: () => Promise<void>; logout: () => Promise<void> }
const AuthContext = createContext<AuthContextValue | null>(null)
export function useAuth(): AuthContextValue {
  const auth = useContext(AuthContext)
  if (!auth) throw new Error('AuthBoundary must wrap the workspace.')
  return auth
}

export function AuthBoundary({ children }: { children: ReactNode }) {
  const [login, setLogin] = useState<LoginConfiguration>({ mode: 'off', providers: [], local: { enabled: false, setupRequired: false, singleAccount: false } })
  const [session, setSession] = useState<Session | null>(null)
  const [loading, setLoading] = useState(true)
  const [settingsLoading, setSettingsLoading] = useState(true)
  const [error, setError] = useState('')
  const [settingsError, setSettingsError] = useState('')
  const generation = useRef(0)
  const settingsGeneration = useRef(0)
  const refresh = useCallback(async () => {
    const requestGeneration = ++generation.current
    try {
      const response = await fetch('/auth/session', { credentials: 'same-origin', cache: 'no-store' })
      if (requestGeneration !== generation.current) return
      if (response.status === 401) { setSession(null); setApiSession(null); setError(''); return }
      if (!response.ok) throw new Error('Could not load your account. Try again.')
      const next = await response.json() as Session
      if (requestGeneration !== generation.current) return
      setApiSession(next)
      setSession(next)
      setError('')
    } catch (failure) {
      if (requestGeneration === generation.current) setError(failure instanceof Error ? failure.message : 'Could not load your account.')
    } finally { if (requestGeneration === generation.current) setLoading(false) }
  }, [])
  const refreshSettings = useCallback(async () => {
    const current = ++settingsGeneration.current
    try {
      const response = await fetch('/auth/config', { credentials: 'same-origin', cache: 'no-store' })
      if (!response.ok) throw new Error('Could not load sign-in settings.')
      const next = loginConfiguration(await response.json())
      if (current !== settingsGeneration.current) return
      setLogin(next)
      setSettingsError('')
    } catch (failure) {
      if (current === settingsGeneration.current) setSettingsError(failure instanceof Error ? failure.message : 'Could not load sign-in settings.')
    } finally { if (current === settingsGeneration.current) setSettingsLoading(false) }
  }, [])
  useEffect(() => {
    void refresh()
    void refreshSettings()
    return () => { ++generation.current; ++settingsGeneration.current }
  }, [refresh, refreshSettings])
  useEffect(() => {
    const check = () => { if (document.visibilityState === 'visible') void refresh() }
    document.addEventListener('visibilitychange', check)
    window.addEventListener('foundry-session-expired', check)
    return () => {
      document.removeEventListener('visibilitychange', check)
      window.removeEventListener('foundry-session-expired', check)
    }
  }, [refresh])
  const logout = useCallback(async () => {
    if (!session) return
    ++generation.current
    const response = await fetch('/auth/logout', {
      method: 'POST', credentials: 'same-origin',
      headers: { 'X-Foundry-CSRF': session.csrfToken },
    })
    ++generation.current
    if (!response.ok && response.status !== 401) throw new Error('Could not sign out. Try again.')
    setApiSession(null)
    setSession(null)
    setLoading(false)
    await refreshSettings()
  }, [session, refreshSettings])
  const refreshAll = useCallback(async () => { await Promise.all([refresh(), refreshSettings()]) }, [refresh, refreshSettings])
  if (loading || (!session && settingsLoading)) return <main className="flex min-h-screen items-center justify-center"><p role="status">Loading…</p></main>
  if (!session) return <main className="flex min-h-screen items-center justify-center bg-background p-6">
    <div className="flex w-full max-w-sm flex-col items-center gap-5">
      <h1 className="text-2xl font-semibold">{login.mode === 'dashboard' ? 'Your teams' : 'Studio'}</h1>
      {(error || settingsError) && <p role="alert" className="text-sm text-destructive">{error || settingsError}</p>}
      {!settingsError && login.local.enabled && <LocalSignIn key={String(login.local.setupRequired)} setupRequired={login.local.setupRequired} singleAccount={login.local.singleAccount} onAuthenticated={refreshAll} />}
      {!settingsError && (login.mode === 'tenant' || login.providers.length > 0) && <div className={`grid w-full gap-2${login.local.enabled ? ' border-t border-border pt-5' : ''}`}>
        {login.mode === 'tenant' ? <Button onClick={() => window.location.assign('/auth/login')}>Sign in</Button> : login.providers.map(provider => <Button variant={login.local.enabled ? 'outline' : 'default'} key={provider.id} onClick={() => window.location.assign(`/auth/login?provider=${encodeURIComponent(provider.id)}`)}>Sign in with {provider.name}</Button>)}
      </div>}
      {!settingsError && !login.local.enabled && login.mode !== 'tenant' && login.providers.length === 0 && <p role="alert" className="text-sm text-destructive">Sign-in is not configured for this installation.</p>}
      {(error || settingsError) && <Button variant="ghost" onClick={() => void refreshAll()}>Try again</Button>}
    </div>
  </main>
  return <AuthContext.Provider value={{ session, localEnabled: login.local.enabled, refresh: refreshAll, logout }}><Fragment key={session.user.id}>{children}</Fragment></AuthContext.Provider>
}
