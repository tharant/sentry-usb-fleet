/** An API token as listed by the Pi. The token itself is never listed. */
export interface ApiToken {
  id: string
  name: string
  /** Unix seconds. */
  createdAt: number
  /** Unix seconds; null until first used. */
  lastUsedAt: number | null
}

export interface ApiTokenList {
  /** False when no web login is set; tokens can't be created then. */
  authRequired: boolean
  tokens: ApiToken[]
}

/** Returned once, by create: the only time the plaintext token exists. */
export interface CreatedApiToken {
  id: string
  name: string
  createdAt: number
  token: string
}

async function errorMessage(res: Response, fallback: string): Promise<string> {
  try {
    const body = await res.json()
    if (body && typeof body.error === "string") return body.error
  } catch {
    // not JSON
  }
  return fallback
}

export async function fetchApiTokens(): Promise<ApiTokenList> {
  const res = await fetch("/api/auth/tokens")
  if (!res.ok) throw new Error(await errorMessage(res, `API tokens: ${res.status}`))
  const data = await res.json()
  return {
    authRequired: data?.authRequired !== false,
    tokens: Array.isArray(data?.tokens) ? data.tokens : [],
  }
}

export async function createApiToken(name: string): Promise<CreatedApiToken> {
  const res = await fetch("/api/auth/tokens", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name }),
  })
  if (!res.ok) throw new Error(await errorMessage(res, "Could not create the token"))
  return res.json()
}

export async function revokeApiToken(id: string): Promise<void> {
  const res = await fetch(`/api/auth/tokens/${encodeURIComponent(id)}`, { method: "DELETE" })
  if (!res.ok) throw new Error(await errorMessage(res, "Could not revoke the token"))
}
