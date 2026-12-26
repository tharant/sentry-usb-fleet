/** Tailscale / Headscale settings and their wizard validation. */

export const TAILSCALE_ENABLED_KEY = "TAILSCALE_ENABLED"
export const TAILSCALE_LOGIN_SERVER_KEY = "TAILSCALE_LOGIN_SERVER"
export const TAILSCALE_HOSTNAME_KEY = "TAILSCALE_HOSTNAME"
export const TAILSCALE_AUTH_KEY_KEY = "TAILSCALE_AUTH_KEY"
export const TAILSCALE_ADVERTISE_TAGS_KEY = "TAILSCALE_ADVERTISE_TAGS"
export const TAILSCALE_ACCEPT_ROUTES_KEY = "TAILSCALE_ACCEPT_ROUTES"
export const TAILSCALE_ACCEPT_DNS_KEY = "TAILSCALE_ACCEPT_DNS"

export const TAILSCALE_HINT =
  "Join this Pi to your Tailscale or Headscale tailnet. Set a web username and password under Security: " +
  "any device on the tailnet can reach this Pi at its tailnet address."

type Data = Record<string, string | undefined>

export function tailscaleEnabled(data: Data): boolean {
  const value = (data[TAILSCALE_ENABLED_KEY] ?? "").trim().toLowerCase()
  return ["true", "yes", "1", "on"].includes(value)
}

export function tailscaleLoginServerError(data: Data): string | null {
  const raw = (data[TAILSCALE_LOGIN_SERVER_KEY] ?? "").trim()
  if (!raw) return null
  if (raw.length > 512 || /[\s@?#]/.test(raw)) {
    return "Tailscale Login Server must be a single http:// or https:// URL."
  }
  const lower = raw.toLowerCase()
  if (!lower.startsWith("http://") && !lower.startsWith("https://")) {
    return "Tailscale Login Server must start with http:// or https://."
  }
  const rest = lower.startsWith("https://") ? lower.slice(8) : lower.slice(7)
  const authority = rest.split("/")[0] ?? ""
  if (!authority) return "Tailscale Login Server is missing a host name."
  return null
}

export function tailscaleHostnameError(data: Data): string | null {
  const raw = (data[TAILSCALE_HOSTNAME_KEY] ?? "").trim()
  if (!raw) return null
  return /^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/.test(raw)
    ? null
    : "Tailscale Hostname must be letters, numbers and hyphens only, 1 to 63 characters."
}

export function tailscaleAuthKeyError(data: Data): string | null {
  const raw = (data[TAILSCALE_AUTH_KEY_KEY] ?? "").trim()
  if (!raw) return null
  const hasControl = [...raw].some((ch) => ch.charCodeAt(0) < 0x20 || ch.charCodeAt(0) === 0x7f)
  return raw.length > 512 || /\s/.test(raw) || hasControl
    ? "Tailscale auth key must be a single key with no spaces."
    : null
}

export function tailscaleTagsError(data: Data): string | null {
  const raw = (data[TAILSCALE_ADVERTISE_TAGS_KEY] ?? "").trim()
  if (!raw) return null
  for (const part of raw.split(",")) {
    const tag = part.trim()
    const name = tag.startsWith("tag:") ? tag.slice(4) : ""
    if (!name || name.length > 64 || !/^[A-Za-z0-9_-]+$/.test(name)) {
      return "Tailscale tags must look like tag:name, separated by commas."
    }
  }
  return null
}

export function tailscaleError(data: Data): string | null {
  return tailscaleLoginServerError(data)
    ?? tailscaleHostnameError(data)
    ?? tailscaleAuthKeyError(data)
    ?? tailscaleTagsError(data)
}
