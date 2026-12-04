import { useCallback, useEffect, useState } from "react"
import { ContentCopyIcon, DeleteIcon, KeyIcon } from "@/components/icons"
import { PrefCard } from "@/components/settings/PrefCard"
import {
  createApiToken,
  fetchApiTokens,
  revokeApiToken,
  type ApiToken,
  type ApiTokenList,
  type CreatedApiToken,
} from "@/api/tokens"

function formatTime(unix: number | null): string {
  if (!unix) return "never"
  return new Date(unix * 1000).toLocaleString()
}

/** Copies over plain HTTP too, where navigator.clipboard is unavailable. */
async function copyText(text: string): Promise<boolean> {
  if (navigator.clipboard && window.isSecureContext) {
    try {
      await navigator.clipboard.writeText(text)
      return true
    } catch {
      // fall through
    }
  }
  const ta = document.createElement("textarea")
  ta.value = text
  ta.setAttribute("readonly", "")
  ta.style.position = "fixed"
  ta.style.opacity = "0"
  document.body.appendChild(ta)
  ta.select()
  let ok: boolean
  try {
    ok = document.execCommand("copy")
  } catch {
    ok = false
  }
  document.body.removeChild(ta)
  return ok
}

export function ApiTokensSection() {
  const [tokens, setTokens] = useState<ApiToken[]>([])
  const [authRequired, setAuthRequired] = useState(true)
  const [loaded, setLoaded] = useState(false)
  const [name, setName] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [created, setCreated] = useState<CreatedApiToken | null>(null)
  const [copied, setCopied] = useState(false)

  const apply = useCallback((list: ApiTokenList) => {
    setTokens(list.tokens)
    setAuthRequired(list.authRequired)
    setLoaded(true)
  }, [])

  const load = useCallback(
    () =>
      fetchApiTokens().then(apply, (e: unknown) => {
        setError(e instanceof Error ? e.message : "Could not load API tokens")
        setLoaded(true)
      }),
    [apply],
  )

  useEffect(() => {
    let active = true
    fetchApiTokens().then(
      (list) => {
        if (active) apply(list)
      },
      (e: unknown) => {
        if (!active) return
        setError(e instanceof Error ? e.message : "Could not load API tokens")
        setLoaded(true)
      },
    )
    return () => {
      active = false
    }
  }, [apply])

  async function handleCreate() {
    const trimmed = name.trim()
    if (!trimmed) return
    setBusy(true)
    setError(null)
    try {
      setCreated(await createApiToken(trimmed))
      setCopied(false)
      setName("")
      await load()
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not create the token")
    } finally {
      setBusy(false)
    }
  }

  async function handleRevoke(token: ApiToken) {
    setError(null)
    try {
      await revokeApiToken(token.id)
      if (created?.id === token.id) setCreated(null)
      await load()
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not revoke the token")
    }
  }

  async function handleCopy() {
    if (!created) return
    if (await copyText(created.token)) setCopied(true)
    else setError("Copy failed. Select the token and copy it by hand.")
  }

  return (
    <PrefCard icon={<KeyIcon className="h-3.5 w-3.5" />} halo="slate" title="API tokens">
      <p className="t-xs">
        Let scripts and iOS Shortcuts change lock chimes, Away Mode and Travel Mode and read status,
        using the header <code>Authorization: Bearer &lt;token&gt;</code>. Tokens can't reach
        anything else. The Pi serves plain HTTP, so only use tokens on networks you trust.
        Tokens aren't included in config backups, and changing the web password doesn't revoke them.
      </p>

      {error && (
        <p role="alert" className="text-xs text-rose-300">
          {error}
        </p>
      )}

      {created && (
        <div className="space-y-2 rounded-lg border border-amber-400/30 bg-amber-400/5 p-3">
          <p className="text-xs text-amber-200">
            Copy the token for "{created.name}" now. It won't be shown again.
          </p>
          <code className="block break-all rounded bg-black/30 px-2 py-1.5 font-mono text-xs text-slate-200 select-all">
            {created.token}
          </code>
          <div className="flex gap-2">
            <button
              onClick={handleCopy}
              className="rounded-lg border border-white/10 bg-white/5 px-3 py-1.5 text-xs font-medium text-slate-300 transition-colors hover:bg-white/10"
            >
              <ContentCopyIcon className="mr-1.5 inline h-3.5 w-3.5" />
              {copied ? "Copied" : "Copy"}
            </button>
            <button
              onClick={() => setCreated(null)}
              className="rounded-lg border border-white/10 bg-white/5 px-3 py-1.5 text-xs font-medium text-slate-300 transition-colors hover:bg-white/10"
            >
              Done
            </button>
          </div>
        </div>
      )}

      {loaded && !authRequired && (
        <p className="t-xs text-slate-400">
          Set a web username and password first; without them the API is open and tokens aren't
          needed.
        </p>
      )}

      {loaded && authRequired && (
        <form
          className="flex flex-wrap gap-2"
          onSubmit={(e) => {
            e.preventDefault()
            void handleCreate()
          }}
        >
          <input
            aria-label="Token name"
            placeholder="Name, e.g. iPhone Shortcuts"
            maxLength={64}
            value={name}
            onChange={(e) => setName(e.target.value)}
            className="min-w-0 flex-1 rounded-lg border border-white/10 bg-white/5 px-3 py-1.5 text-xs text-slate-200 placeholder:text-slate-500"
          />
          <button
            type="submit"
            disabled={busy || !name.trim()}
            className="rounded-lg border border-white/10 bg-white/5 px-3 py-1.5 text-xs font-medium text-slate-300 transition-colors hover:bg-white/10 disabled:opacity-50"
          >
            Create token
          </button>
        </form>
      )}

      {tokens.length > 0 && (
        <ul className="divide-y divide-white/5">
          {tokens.map((token) => (
            <li key={token.id} className="flex items-center justify-between gap-2 py-1.5">
              <div className="min-w-0">
                <p className="truncate text-xs font-medium text-slate-200">{token.name}</p>
                <p className="text-[11px] text-slate-500">
                  Created {formatTime(token.createdAt)} · Last used {formatTime(token.lastUsedAt)}
                </p>
              </div>
              <button
                aria-label={`Revoke ${token.name}`}
                onClick={() => void handleRevoke(token)}
                className="shrink-0 rounded-lg border border-white/10 bg-white/5 px-2 py-1 text-xs text-rose-300 transition-colors hover:bg-rose-500/10"
              >
                <DeleteIcon className="mr-1 inline h-3.5 w-3.5" />
                Revoke
              </button>
            </li>
          ))}
        </ul>
      )}
    </PrefCard>
  )
}
