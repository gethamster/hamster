/** Validate server-owned sign-in choices without inventing an external provider. */
export function loginConfiguration(value) {
  if (!value || typeof value.mode !== 'string' || !Array.isArray(value.providers)) {
    throw new Error('Could not load sign-in settings.')
  }
  const providers = value.providers.map(provider => {
    if (!provider || typeof provider.id !== 'string' || typeof provider.name !== 'string') {
      throw new Error('Could not load sign-in settings.')
    }
    return { id: provider.id, name: provider.name }
  })
  return {
    mode: value.mode,
    providers,
    local: {
      enabled: value.local?.enabled === true,
      setupRequired: value.local?.enabled === true && value.local?.setupRequired === true,
      singleAccount: value.local?.enabled === true && value.local?.singleAccount === true,
    },
  }
}

/** Keep passwords unchanged while normalizing the local account identifier. */
export function localCredentials(form) {
  const username = String(form.get('username') ?? '').trim().toLowerCase()
  const password = String(form.get('password') ?? '')
  if (!/^[a-z0-9][a-z0-9._-]{2,63}$/.test(username)) {
    throw new Error('Use 3–64 letters, numbers, dots, underscores, or hyphens for your username.')
  }
  if (password.length < 12 || password.length > 1024) {
    throw new Error('Use a password with 12–1024 characters.')
  }
  return { username, password }
}

export function localSetup(form) {
  const credentials = localCredentials(form)
  const setupToken = String(form.get('setupToken') ?? '').trim()
  const name = String(form.get('name') ?? '').trim()
  if (!setupToken) throw new Error('Enter the setup code from your local installation.')
  if (!name || name.length > 200) throw new Error('Enter a name with up to 200 characters.')
  return { ...credentials, setupToken, name }
}

export function localPassword(form) {
  const password = String(form.get('password') ?? '')
  if (password.length < 12 || password.length > 1024) throw new Error('Use a password with 12–1024 characters.')
  return { password }
}

export function localAccountUpdate(form, configured) {
  const credentials = localPassword(form)
  if (!configured) return credentials
  const currentPassword = String(form.get('currentPassword') ?? '')
  if (!currentPassword || currentPassword.length > 1024) throw new Error('Enter your current local password.')
  return { ...credentials, currentPassword }
}
