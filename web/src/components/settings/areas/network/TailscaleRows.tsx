import { useEffect, useState } from "react"
import { SecretInput } from "@/components/setup/SecretInput"
import { RowButton, RowError, RowSwitch, SettingRow, SettingsBlock } from "@/components/settings/rows/SettingsRows"
import { Pill } from "@/components/ui/Pill"
import { Row } from "@/components/ui/StatusTile"
import { useConfigDraft, useSetting } from "@/lib/settings/configDraft"
import {
  TAILSCALE_ACCEPT_DNS_KEY,
  TAILSCALE_ACCEPT_ROUTES_KEY,
  TAILSCALE_ADVERTISE_TAGS_KEY,
  TAILSCALE_AUTH_KEY_KEY,
  TAILSCALE_ENABLED_KEY,
  TAILSCALE_HINT,
  TAILSCALE_HOSTNAME_KEY,
  TAILSCALE_LOGIN_SERVER_KEY,
  tailscaleAuthKeyError,
  tailscaleEnabled,
  tailscaleHostnameError,
  tailscaleLoginServerError,
  tailscaleTagsError,
} from "@/lib/setup/tailscale"
import { fieldClass } from "./fieldStyles"

interface TailscaleStatus {
  installed: boolean
  enabled: boolean
  service_enabled: boolean
  service_active: boolean
  backend_state: string
  auth_url: string | null
  hostname: string | null
  dns_name: string | null
  tailscale_ips: string[]
  online: boolean
  version: string | null
  health: string[]
  login_server: string | null
  tailscale_hostname: string | null
  advertise_tags: string[]
  accept_routes: boolean
  accept_dns: boolean
  enrollment_key_saved: boolean
  error: string | null
  connecting: boolean
  action_error: string | null
}

const TRUTHY = ["true", "yes", "1", "on"]
const isOn = (value: string | undefined) => TRUTHY.includes((value ?? "").trim().toLowerCase())

function statusPill(status: TailscaleStatus | null): { kind: "accent" | "amber" | "slate" | "sky"; label: string } {
  if (!status) return { kind: "slate", label: "Loading" }
  if (!status.installed) return { kind: "slate", label: "Not installed" }
  if (status.backend_state === "Running") return { kind: status.online ? "accent" : "amber", label: status.online ? "Connected" : "Offline" }
  if (status.backend_state === "NeedsLogin") return { kind: "amber", label: "Sign in needed" }
  if (status.backend_state === "Stopped") return { kind: "slate", label: "Disconnected" }
  if (status.service_active) return { kind: "sky", label: "Starting" }
  return { kind: "slate", label: "Not running" }
}

export function TailscaleRows() {
  const { draft } = useConfigDraft()
  const enabled = useSetting(TAILSCALE_ENABLED_KEY)
  const hostname = useSetting(TAILSCALE_HOSTNAME_KEY)
  const systemHostname = useSetting("SENTRYUSB_HOSTNAME")
  const loginServer = useSetting(TAILSCALE_LOGIN_SERVER_KEY)
  const authKey = useSetting(TAILSCALE_AUTH_KEY_KEY)
  const tags = useSetting(TAILSCALE_ADVERTISE_TAGS_KEY)
  const acceptRoutes = useSetting(TAILSCALE_ACCEPT_ROUTES_KEY)
  const acceptDns = useSetting(TAILSCALE_ACCEPT_DNS_KEY)
  const on = tailscaleEnabled(draft)
  const loginError = tailscaleLoginServerError(draft)
  const hostError = tailscaleHostnameError(draft)
  const keyError = tailscaleAuthKeyError(draft)
  const tagError = tailscaleTagsError(draft)

  const [status, setStatus] = useState<TailscaleStatus | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [confirmLogout, setConfirmLogout] = useState(false)
  const [refresh, setRefresh] = useState(0)

  useEffect(() => {
    let cancelled = false
    fetch("/api/tailscale/status", { cache: "no-store" })
      .then(async (response) => {
        if (!response.ok) throw new Error("status read failed")
        return await response.json() as TailscaleStatus
      })
      .then((data) => { if (!cancelled) setStatus(data) })
      .catch(() => {
        // Leave the last good status; the next poll retries.
      })
    return () => { cancelled = true }
  }, [refresh])

  useEffect(() => {
    const delay = status?.connecting || status?.backend_state === "NeedsLogin" || status?.backend_state === "Starting" ? 1500 : 5000
    const timer = setTimeout(() => setRefresh((value) => value + 1), delay)
    return () => clearTimeout(timer)
  }, [status, refresh])

  async function act(path: string, method = "POST") {
    if (busy) return
    setBusy(true)
    setActionError(null)
    try {
      const response = await fetch(path, { method })
      if (!response.ok) {
        const body = await response.json().catch(() => ({})) as { error?: string }
        throw new Error(body.error || `Request failed (${response.status})`)
      }
      setRefresh((value) => value + 1)
    } catch (error) {
      setActionError(error instanceof Error ? error.message : "Tailscale action failed")
    } finally {
      setBusy(false)
    }
  }

  const pill = statusPill(status)
  const running = status?.backend_state === "Running"
  const canAct = !!status?.installed && !!status?.service_active
  const showStatus = on || !!status?.installed

  return (
    <>
      <SettingRow id="tailscale" settingKey={TAILSCALE_ENABLED_KEY} label="Tailscale VPN" hint={TAILSCALE_HINT}>
        <RowSwitch label="Tailscale VPN" checked={on} disabled={!enabled.ready}
          onChange={(next) => enabled.set(next ? "true" : "false")} />
      </SettingRow>

      {on && <>
        <SettingRow id="tailscale-hostname" settingKey={TAILSCALE_HOSTNAME_KEY} label="Tailscale hostname"
          hint="Defaults to the device hostname. This is the name shown in your tailnet."
          below={hostError && <RowError>{hostError}</RowError>}>
          <input type="text" aria-label="Tailscale hostname" value={hostname.value}
            placeholder={systemHostname.value || "sentryusb"} autoComplete="off" spellCheck={false}
            onChange={(event) => hostname.set(event.target.value)}
            className={fieldClass(!!hostError, "w-[200px]")} />
        </SettingRow>
        <SettingRow id="tailscale-login-server" settingKey={TAILSCALE_LOGIN_SERVER_KEY} label="Login server"
          hint="Leave empty for Tailscale, or enter your Headscale URL."
          below={loginError && <RowError>{loginError}</RowError>}>
          <input type="text" aria-label="Tailscale login server" value={loginServer.value}
            placeholder="https://controlplane.tailscale.com" autoComplete="off" spellCheck={false}
            onChange={(event) => loginServer.set(event.target.value)}
            className={fieldClass(!!loginError, "w-[280px]")} />
        </SettingRow>
        <SettingRow id="tailscale-tags" settingKey={TAILSCALE_ADVERTISE_TAGS_KEY} label="Tags"
          hint="Optional comma-separated tags, e.g. tag:sentryusb"
          below={tagError && <RowError>{tagError}</RowError>}>
          <input type="text" aria-label="Tailscale tags" value={tags.value} placeholder="tag:sentryusb"
            autoComplete="off" spellCheck={false} onChange={(event) => tags.set(event.target.value)}
            className={fieldClass(!!tagError, "w-[220px]")} />
        </SettingRow>
        <SettingRow id="tailscale-auth-key" settingKey={TAILSCALE_AUTH_KEY_KEY} label="Auth key (one-time)"
          hint="Used once to join and removed from the Pi after connecting. Leave empty to sign in in a browser."
          below={keyError ? <RowError>{keyError}</RowError>
            : status?.enrollment_key_saved && !authKey.staged
              ? <p className="text-[11.5px] text-slate-500">A one-time enrollment key is staged and will be used on the next setup run.</p>
              : null}>
          <SecretInput label="Tailscale auth key" value={authKey.value} placeholder="Optional one-time key"
            onChange={(value) => authKey.set(value)} className={fieldClass(!!keyError, "w-[240px] pr-8")} />
        </SettingRow>
        <SettingRow id="tailscale-accept-routes" settingKey={TAILSCALE_ACCEPT_ROUTES_KEY} label="Accept routes"
          hint="Needed when the archive is reached through a subnet router.">
          <RowSwitch label="Accept routes" checked={isOn(acceptRoutes.value)} disabled={!acceptRoutes.ready}
            onChange={(next) => acceptRoutes.set(next ? "true" : "false")} />
        </SettingRow>
        <SettingRow id="tailscale-accept-dns" settingKey={TAILSCALE_ACCEPT_DNS_KEY} label="Use MagicDNS"
          hint="Off keeps this Pi's current DNS. Turn on if you reach the archive by MagicDNS name.">
          <RowSwitch label="Use MagicDNS" checked={isOn(acceptDns.value)} disabled={!acceptDns.ready}
            onChange={(next) => acceptDns.set(next ? "true" : "false")} />
        </SettingRow>
      </>}

      {showStatus && <SettingsBlock id="tailscale-status">
        <div className="flex flex-wrap items-start gap-3 px-3.5 py-3">
          <div className="min-w-[160px] flex-1 space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <span className="t-md font-medium">Connection</span>
              <Pill kind={pill.kind}>{pill.label}</Pill>
              {status?.version && <span className="t-xs">v{status.version.replace(/^v/, "")}</span>}
            </div>
            {status?.dns_name && <Row label="Tailnet name" value={<span className="t-mono">{status.dns_name}</span>} />}
            {!!status?.tailscale_ips.length && (
              <Row label="Tailnet IP" value={<span className="t-mono">{status.tailscale_ips.join(", ")}</span>} />
            )}
            {status?.hostname && !status.dns_name && <Row label="Machine" value={status.hostname} />}
            {status?.auth_url && (
              <p className="t-xs break-all">
                <a href={status.auth_url} target="_blank" rel="noopener noreferrer" className="text-blue-400 hover:text-blue-300">
                  Open the Tailscale sign-in page
                </a>
              </p>
            )}
            {status && !status.installed && (
              <p className="t-xs">Not installed yet. Apply the Tailscale settings to install and start it.</p>
            )}
            {status?.installed && status.enabled && !status.service_active && (
              <p className="t-xs">Tailscale is not running. Apply the settings to start it.</p>
            )}
            {status?.error && <p role="alert" className="text-[11.5px] text-red-300">{status.error}</p>}
            {status?.action_error && <p role="alert" className="text-[11.5px] text-red-300">{status.action_error}</p>}
            {actionError && <p role="alert" className="text-[11.5px] text-red-300">{actionError}</p>}
            {status?.connecting && <p className="t-xs">Talking to Tailscale...</p>}
            {confirmLogout && (
              <div className="flex flex-wrap items-center gap-2 pt-1">
                <p className="w-full text-xs text-slate-400">Sign out this Pi? It needs to sign in again to rejoin the tailnet.</p>
                <RowButton kind="destructive" disabled={busy}
                  onClick={() => { setConfirmLogout(false); void act("/api/tailscale/logout") }}>Yes, sign out</RowButton>
                <RowButton disabled={busy} onClick={() => setConfirmLogout(false)}>Cancel</RowButton>
              </div>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {canAct && !running && (
              <RowButton kind="primary" disabled={busy}
                onClick={() => void act("/api/tailscale/connect")}>
                {status?.auth_url ? "Restart sign-in" : "Connect"}
              </RowButton>
            )}
            {canAct && running && (
              <RowButton disabled={busy} onClick={() => void act("/api/tailscale/disconnect")}>Disconnect</RowButton>
            )}
            {status?.installed && !confirmLogout && (
              <RowButton kind="danger" disabled={busy} onClick={() => setConfirmLogout(true)}>Sign out</RowButton>
            )}
          </div>
        </div>
      </SettingsBlock>}
    </>
  )
}
