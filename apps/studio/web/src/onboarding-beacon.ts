/**
 * Lightweight, privacy-safe onboarding funnel beacon (`POST /api/v1/onboarding/events`).
 * Uses `navigator.sendBeacon` with `fetch(..., { keepalive: true })` fallback.
 * Never sends PII, raw query strings, or freeform user text.
 */

export type OnboardingClientEvent =
  | 'login_viewed'
  | 'first_project_viewed'
  | 'first_project_non_admin_blocked'
  | 'agent_consent_viewed'
  | 'agent_consent_cancelled'
  | 'agent_connections_opened'
  | 'agent_kit_command_copied'
  | 'slack_setup_started'
  | 'github_setup_started'
  | 'client_error';

export type OnboardingEventDetails = {
  route?: string;
  orgId?: string;
  projectId?: string;
  errorCode?: string;
  digest?: string;
};

const ENDPOINT = '/api/v1/onboarding/events';

/** Deterministic 32-bit FNV-1a hex digest of a sanitized error label (no PII). */
export function errorDigest(input: string): string {
  const normalized = input.replace(/\s+/g, ' ').trim().slice(0, 200);
  let hash = 0x811c9dc5;
  for (let i = 0; i < normalized.length; i++) {
    hash ^= normalized.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return `err_${hash.toString(16).padStart(8, '0')}`;
}

function currentRoute(): string {
  try {
    return window.location.pathname.slice(0, 128);
  } catch {
    return '/';
  }
}

export function sendOnboardingEvent(
  event: OnboardingClientEvent,
  details: OnboardingEventDetails = {},
): void {
  try {
    const payload: Record<string, string> = {
      event,
      route: (details.route ?? currentRoute()).slice(0, 128),
    };
    if (details.orgId) payload.orgId = details.orgId;
    if (details.projectId) payload.projectId = details.projectId;
    if (details.errorCode) payload.errorCode = details.errorCode.slice(0, 64);
    if (details.digest) payload.digest = details.digest.slice(0, 64);

    const body = JSON.stringify(payload);
    if (typeof navigator !== 'undefined' && typeof navigator.sendBeacon === 'function') {
      const sent = navigator.sendBeacon(
        ENDPOINT,
        new Blob([body], { type: 'application/json' }),
      );
      if (sent) return;
    }
    if (typeof fetch === 'function') {
      void fetch(ENDPOINT, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body,
        keepalive: true,
        credentials: 'same-origin',
      }).catch(() => {});
    }
  } catch {
    // Telemetry must never break the UI.
  }
}

let errorBeaconInstalled = false;

/** Installs global `error` and `unhandledrejection` listeners (idempotent). */
export function installClientErrorBeacon(): void {
  if (errorBeaconInstalled || typeof window === 'undefined') return;
  errorBeaconInstalled = true;

  window.addEventListener('error', (event: ErrorEvent) => {
    const label = event.error instanceof Error
      ? `${event.error.name}:${event.error.message}`
      : event.message || 'window_error';
    sendOnboardingEvent('client_error', {
      route: currentRoute(),
      digest: errorDigest(label),
    });
  });

  window.addEventListener('unhandledrejection', (event: PromiseRejectionEvent) => {
    const reason = event.reason;
    const label = reason instanceof Error
      ? `${reason.name}:${reason.message}`
      : typeof reason === 'string'
        ? reason
        : 'unhandled_rejection';
    sendOnboardingEvent('client_error', {
      route: currentRoute(),
      digest: errorDigest(label),
    });
  });
}
