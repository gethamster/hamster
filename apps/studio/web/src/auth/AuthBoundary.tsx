import { createContext, useCallback, useContext, useEffect, useRef, useState, Fragment, type ReactNode } from 'react'
import { Button } from '../components/ui/button'
import { setApiSession, type Session } from '../api'
export type { Session } from '../api'

type AuthContextValue = { session: Session; refresh: () => Promise<void>; logout: () => Promise<void> }
const AuthContext = createContext<AuthContextValue | null>(null)
export function useAuth(): AuthContextValue {
  const auth = useContext(AuthContext)
  if (!auth) throw new Error('AuthBoundary must wrap the workspace.')
  return auth
}

export function AuthBoundary({ children }: { children: ReactNode }) {
  const [login, setLogin] = useState<{ mode: string; providers: { id: string; name: string }[] }>({ mode: 'off', providers: [{ id: 'google', name: 'Google' }] })
  const [session, setSession] = useState<Session | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const generation = useRef(0)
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
  useEffect(() => { void refresh() }, [refresh])
  useEffect(() => {
    let current = true
    fetch('/auth/config', { credentials: 'same-origin', cache: 'no-store' })
      .then(response => { if (!response.ok) throw new Error('Could not load sign-in settings.'); return response.json() })
      .then(value => { if (current) setLogin(value) })
      .catch(failure => { if (current) setError(failure.message) })
    return () => { current = false }
  }, [])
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
  }, [session])
  if (loading) return <main className="flex min-h-screen items-center justify-center"><p role="status">Loading…</p></main>
  if (!session) return <main className="flex min-h-screen items-center justify-center bg-background p-6"><div className="flex max-w-sm flex-col items-center gap-5"><h1 className="text-2xl font-semibold">{login.mode === 'dashboard' ? 'Your teams' : 'Studio'}</h1>{error && <p role="alert" className="text-sm text-destructive">{error}</p>}{login.mode === 'tenant' ? <Button onClick={() => window.location.assign('/auth/login')}>Sign in</Button> : login.providers.map(provider => <Button key={provider.id} onClick={() => window.location.assign(`/auth/login?provider=${encodeURIComponent(provider.id)}`)}>Sign in with {provider.name}</Button>)}{error && <Button variant="ghost" onClick={() => void refresh()}>Try again</Button>}</div></main>
  return <AuthContext.Provider value={{ session, refresh, logout }}><Fragment key={session.user.id}>{children}</Fragment></AuthContext.Provider>
}
