import { CircleAlert } from 'lucide-react'
import { EXPIRED_DRAFT_KEPT, SESSION_ENDED_MESSAGE, SESSION_EXPIRED_MESSAGE } from '../session-expiry.mjs'
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, Fragment, type ReactNode } from 'react'
import { QueryClientProvider } from '@tanstack/react-query'
import { ApiError, setApiSession, type Session } from '../api'
import { createWorkspaceQueryClient } from '../workspace-query-client'
import { Login } from './Login'
import { AuthMessage } from './AuthField'
import { failureMessage } from './identity-client'
import { StandaloneLoadingShell, WorkspaceLoadingShell } from '../components/LoadingShell'
import { Button } from '../components/ui/button'
import { isTransientError, NetworkError, userMessage } from '../api-errors.mjs'
import { useRefreshOnReturn } from '../hooks/useRefreshOnReturn'
import { PRODUCT_NAME } from '../product-name.mjs'
import { consumeSessionBootstrap, reconcileSession, startSessionBootstrap, usesWorkspaceLoadingShell } from './session-bootstrap.mjs'
export type { Session } from '../api'

// Kick off GET /auth/session at module evaluation so it runs in parallel with React mount.
if (typeof window !== 'undefined') startSessionBootstrap()

const REFRESH_INTERVAL = 5 * 60_000
const MAX_RETRY_DELAY = 30_000
const LINK_STEP = /(?:^#|&)(?:invite|reset|join)=/
const DESKTOP_SIGN_IN = 'studio:desktop-sign-in'
const SIGNED_OUT_KEY = 'studio:signed-out'
const SSO_ACCESS_DENIED_KEY = 'studio:sso-access-denied'

function readSignedOut(): boolean {
  try { return sessionStorage.getItem(SIGNED_OUT_KEY) === '1' } catch { return false }
}

function markSignedOut() {
  try { sessionStorage.setItem(SIGNED_OUT_KEY, '1') } catch {}
}

function clearSignedOut() {
  try {
    sessionStorage.removeItem(SIGNED_OUT_KEY)
    sessionStorage.removeItem(SSO_ACCESS_DENIED_KEY)
  } catch {}
}

function desktopSignInBinding(): string | null {
  const binding = new URLSearchParams(window.location.search).get('desktopSignIn')
  try {
    if (binding && /^[0-9a-f]{64}$/.test(binding)) sessionStorage.setItem(DESKTOP_SIGN_IN, binding)
    return sessionStorage.getItem(DESKTOP_SIGN_IN)
  } catch { return binding }
}

function clearDesktopSignInBinding() {
  try { sessionStorage.removeItem(DESKTOP_SIGN_IN) } catch {}
}

type AuthContextValue = { session: Session; refresh: () => Promise<void>; logout: () => Promise<void> }
const AuthContext = createContext<AuthContextValue | null>(null)
export function useAuth(): AuthContextValue {
  const auth = useContext(AuthContext)
  if (!auth) throw new Error('AuthBoundary must wrap the workspace.')
  return auth
}

export function AuthBoundary({ children }: { children: ReactNode }) {
  const [queryClient] = useState(createWorkspaceQueryClient)
  const [session, setSession] = useState<Session | null>(null)
  const [loading, setLoading] = useState(true)
  const [checked, setChecked] = useState(false)
  const [error, setError] = useState('')
  // What sign-in says about the session that ended. A 401 after this tab held a session means it
  // ended under the tab; a sign-out this tab asked for does not. A composer that kept its unsent
  // message says so instead.
  const [expiredNotice, setExpiredNotice] = useState('')
  const [signedOut, setSignedOut] = useState(readSignedOut)
  const [desktopBinding] = useState(desktopSignInBinding)
  const signedIn = useRef(false)
  // Login removes an opened link and a provider sign-in failure from the address; the step they
  // open holds until it is finished.
  const [heldStep, setHeldStep] = useState(() => LINK_STEP.test(window.location.hash)
    || new URLSearchParams(window.location.search).has('identityError'))
  const heldSignIn = useRef(heldStep)
  const generation = useRef(0)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const retryDelay = useRef(1000)
  const pending = useRef<{ controller: AbortController; promise: Promise<void> } | null>(null)
  const signingOut = useRef(false)
  const refresh = useCallback((): Promise<void> => {
    if (signingOut.current) return Promise.resolve()
    if (pending.current) return pending.current.promise
    clearTimeout(timer.current)
    const requestGeneration = generation.current
    const controller = new AbortController()
    const deadline = setTimeout(() => controller.abort(), 15_000)
    const schedule = (delay: number) => {
      timer.current = setTimeout(() => {
        if (document.visibilityState === 'visible') void refresh()
        else schedule(REFRESH_INTERVAL)
      }, delay)
    }
    const promise = (async () => {
      try {
        let response: Response
        try {
          const bootstrapped = consumeSessionBootstrap()
          if (bootstrapped) {
            response = await new Promise<Response>((resolve, reject) => {
              const onAbort = () => reject(controller.signal.reason ?? new DOMException('Aborted', 'AbortError'))
              if (controller.signal.aborted) { onAbort(); return }
              controller.signal.addEventListener('abort', onAbort, { once: true })
              bootstrapped.then(
                value => { controller.signal.removeEventListener('abort', onAbort); resolve(value) },
                reason => { controller.signal.removeEventListener('abort', onAbort); reject(reason) },
              )
            })
          } else {
            response = await fetch('/auth/session', { credentials: 'same-origin', cache: 'no-store', signal: controller.signal })
          }
        } catch (cause) { throw new NetworkError({ cause }) }
        if (requestGeneration !== generation.current) return
        if (response.status === 401) {
          if (signedIn.current) setExpiredNotice(notice => notice || SESSION_ENDED_MESSAGE)
          signedIn.current = false
          queryClient.clear()
          setSession(null); setApiSession(null); setError(''); setChecked(true); setLoading(false)
          window.dispatchEvent(new Event('studio-session-ended'))
          return
        }
        if (!response.ok) throw new ApiError(await failureMessage(response, 'Could not load your account. Refresh the page.'), response.status)
        const next = await response.json() as Session
        if (requestGeneration !== generation.current) return
        const search = new URLSearchParams(window.location.search)
        if (desktopBinding && !heldSignIn.current && !['authRequest', 'identityError', 'mfa'].some(key => search.has(key))) {
          clearDesktopSignInBinding()
          if (next.desktopAuthorization === desktopBinding) {
            window.location.replace('/auth/desktop/authorize')
            return
          }
        }
        setApiSession(next)
        signedIn.current = true
        clearSignedOut()
        setSignedOut(false)
        setSession(previous => reconcileSession(previous, next))
        setChecked(true)
        setLoading(false)
        setExpiredNotice('')
        setError('')
        retryDelay.current = 1000
        schedule(REFRESH_INTERVAL)
      } catch (failure) {
        if (requestGeneration !== generation.current) return
        if (isTransientError(failure)) {
          setError(`Reconnecting to ${PRODUCT_NAME}…`)
          schedule(retryDelay.current)
          retryDelay.current = Math.min(retryDelay.current * 2, MAX_RETRY_DELAY)
        } else {
          setError(userMessage(failure, 'Could not load your account. Refresh the page.'))
          setLoading(false)
        }
      } finally {
        clearTimeout(deadline)
        if (pending.current?.controller === controller) pending.current = null
      }
    })()
    pending.current = { controller, promise }
    return promise
  }, [desktopBinding])
  useEffect(() => {
    void refresh()
    return () => {
      ++generation.current
      clearTimeout(timer.current)
      pending.current?.controller.abort()
      pending.current = null
    }
  }, [refresh])
  useRefreshOnReturn(() => void refresh())
  useEffect(() => {
    const expired = () => void refresh()
    const kept = () => setExpiredNotice(SESSION_EXPIRED_MESSAGE)
    window.addEventListener('studio-session-expired', expired)
    window.addEventListener(EXPIRED_DRAFT_KEPT, kept)
    return () => {
      window.removeEventListener('studio-session-expired', expired)
      window.removeEventListener(EXPIRED_DRAFT_KEPT, kept)
    }
  }, [refresh])
  const logout = useCallback(async () => {
    if (!session || signingOut.current) return
    signingOut.current = true
    ++generation.current
    clearTimeout(timer.current)
    pending.current?.controller.abort()
    pending.current = null
    try {
      const response = await fetch('/auth/session/end', {
        method: 'POST', credentials: 'same-origin',
        headers: { 'X-Studio-CSRF': session.csrfToken },
      })
      if (!response.ok && response.status !== 401) throw new Error('Could not sign out. Try again.')
      signedIn.current = false
      markSignedOut()
      setSignedOut(true)
      queryClient.clear()
      setApiSession(null)
      setSession(null)
      window.dispatchEvent(new Event('studio-session-ended'))
      setChecked(true)
      setLoading(false)
      setError('')
      setExpiredNotice('')
    } catch (failure) {
      timer.current = setTimeout(() => void refresh(), REFRESH_INTERVAL)
      throw failure
    } finally { signingOut.current = false }
  }, [session, refresh])
  const authContextValue = useMemo<AuthContextValue | null>(
    () => (session ? { session, refresh, logout } : null),
    [session, refresh, logout],
  )
  const clearSignedOutState = useCallback(() => {
    clearSignedOut()
    setSignedOut(false)
  }, [])
  const authenticated = () => {
    heldSignIn.current = false
    setHeldStep(false)
    clearSignedOut()
    setSignedOut(false)
    ++generation.current
    pending.current?.controller.abort()
    pending.current = null
    return refresh()
  }
  const activeUserId = useRef<string | null>(null)
  useEffect(() => {
    const nextUserId = session?.user.id ?? null
    if (activeUserId.current !== null && activeUserId.current !== nextUserId) {
      queryClient.clear()
    }
    activeUserId.current = nextUserId
  }, [session?.user.id, queryClient])
  useEffect(() => {
    const clear = () => queryClient.clear()
    window.addEventListener('studio-session-expired', clear)
    return () => {
      window.removeEventListener('studio-session-expired', clear)
      queryClient.clear()
    }
  }, [queryClient])
  if (loading) {
    const label = error || 'Loading…'
    return usesWorkspaceLoadingShell(window.location)
      ? <WorkspaceLoadingShell label={label} />
      : <StandaloneLoadingShell label={label} />
  }
  if (!checked && !session) return <main className="flex min-h-screen flex-col items-center justify-center gap-4"><AuthMessage tone="error" icon={CircleAlert}>{error}</AuthMessage><Button variant="outline" onClick={() => void refresh()}>Try again</Button></main>
  const search = new URLSearchParams(window.location.search)
  const loginRequested = heldStep || ['authRequest', 'mfa'].some(key => search.has(key))
  if (!session || !authContextValue || loginRequested) {
    return <Login onAuthenticated={authenticated} sessionError={error} expiredNotice={expiredNotice} signedOut={signedOut} onClearSignedOut={clearSignedOutState} />
  }
  return <QueryClientProvider client={queryClient}><AuthContext.Provider value={authContextValue}><Fragment key={session.user.id}>{children}</Fragment></AuthContext.Provider></QueryClientProvider>
}
