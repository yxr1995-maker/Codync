import { ARTIFACT_SCHEME } from './artifacts.ts'
import { PLUGIN_SCHEME } from './plugin-bridge.ts'

export const PREVIEW_SCHEME = 'codync-preview'

export interface PrivilegedSchemeRegistration {
  scheme: string
  privileges: {
    standard?: boolean
    secure?: boolean
    supportFetchAPI?: boolean
  }
}

export const ARTIFACT_SCHEME_PRIVILEGE: PrivilegedSchemeRegistration = {
  scheme: ARTIFACT_SCHEME,
  privileges: { standard: true, secure: true },
}

export const PLUGIN_SCHEME_PRIVILEGE: PrivilegedSchemeRegistration = {
  scheme: PLUGIN_SCHEME,
  privileges: { standard: true, secure: true, supportFetchAPI: true },
}

export const PREVIEW_SCHEME_PRIVILEGE: PrivilegedSchemeRegistration = {
  scheme: PREVIEW_SCHEME,
  privileges: { standard: true, secure: true },
}

/** Electron only honours one `protocol.registerSchemesAsPrivileged` call before `app.whenReady()`. */
export const PRIVILEGED_SCHEMES: PrivilegedSchemeRegistration[] = [
  ARTIFACT_SCHEME_PRIVILEGE,
  PLUGIN_SCHEME_PRIVILEGE,
  PREVIEW_SCHEME_PRIVILEGE,
]
