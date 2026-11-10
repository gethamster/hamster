import { SESSION_EXPIRED_MESSAGE } from '../session-expiry.mjs'
import { createContext, useCallback, useContext, useEffect, useRef, useState, Fragment, type ReactNode } from 'react'
import { setApiSession, type Session } from '../api'
import { Login } from './Login'
import { LoadingPulse } from '../components/LoadingPulse'
import { userMessage } from "../api-errors.mjs";
export type { Session } from '../api'

type AuthContextValue = { session: Session; refresh: () => Promise<void>; logout: () => Promise<void> }
const AuthContext = createContext<AuthContextValue | null>(null)
export function useAuth(): AuthContextValue {
  const auth = useContext(AuthContext)
  if (!auth) throw new Error('AuthBoundary must wrap the workspace.')
  return auth
}

export function AuthBoundary({ children }: { children: ReactNode }) {
  const [session, setSession] = useState<Session | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [expired, setExpired] = useState(false)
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
      setExpired(false)
      setError('')
    } catch (failure) {
      if (requestGeneration === generation.current) setError(userMessage(failure, 'Could not load your account. Refresh the page.'))
    } finally { if (requestGeneration === generation.current) setLoading(false) }
  }, [])
  useEffect(() => {
    void refresh()
    return () => { ++generation.current }
  }, [refresh])
  useEffect(() => {
    const check = () => { if (document.visibilityState === 'visible') void refresh() }
    // An expired session shows sign-in at once, even when the tab is not in front.
    const expired = () => { setExpired(true); void refresh() }
    document.addEventListener('visibilitychange', check)
    window.addEventListener('studio-session-expired', expired)
    return () => {
      document.removeEventListener('visibilitychange', check)
      window.removeEventListener('studio-session-expired', expired)
    }
  }, [refresh])
  const logout = useCallback(async () => {
    if (!session) return
    ++generation.current
    const response = await fetch('/auth/session/end', {
      method: 'POST', credentials: 'same-origin',
      headers: { 'X-Studio-CSRF': session.csrfToken },
    })
    ++generation.current
    if (!response.ok && response.status !== 401) throw new Error('Could not sign out. Try again.')
    setApiSession(null)
    setSession(null)
    setLoading(false)
  }, [session])
  if (loading) return <main className="flex min-h-screen items-center justify-center"><LoadingPulse label="Loading…" /></main>
  const loginRequested = ['authRequest', 'mfa'].some(key => new URLSearchParams(window.location.search).has(key)) || /(?:^#|&)(?:invite|reset)=/.test(window.location.hash)
  if (!session || loginRequested) return <Login onAuthenticated={refresh} sessionError={error || (expired ? SESSION_EXPIRED_MESSAGE : '')} />
  return <AuthContext.Provider value={{ session, refresh, logout }}><Fragment key={session.user.id}>{children}</Fragment></AuthContext.Provider>
}
