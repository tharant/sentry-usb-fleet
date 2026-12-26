import assert from "node:assert/strict"
import test from "node:test"
import { act, createElement, type ReactNode } from "react"
import { Window } from "happy-dom"
import { configDraft, resetConfigDraftForTests } from "../../../../lib/settings/configDraft.ts"
import { TailscaleRows } from "./TailscaleRows.tsx"

interface Harness {
  container: HTMLElement
  writes: string[]
  render: (node: ReactNode) => Promise<void>
  settle: () => Promise<void>
  switchFor: (label: string) => HTMLInputElement
  text: () => string
}

async function harness(
  config: Record<string, string>,
  status: Record<string, unknown>,
  run: (h: Harness) => Promise<void>,
) {
  const win = new Window({ url: "http://localhost/settings" })
  const values = {
    window: win, document: win.document, navigator: win.navigator, localStorage: win.localStorage,
    Element: win.Element, HTMLElement: win.HTMLElement, CustomEvent: win.CustomEvent, Event: win.Event,
    IS_REACT_ACT_ENVIRONMENT: true,
  }
  const descriptors = Object.keys(values).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const)
  for (const [key, value] of Object.entries(values)) Object.defineProperty(globalThis, key, { configurable: true, value })
  const oldFetch = globalThis.fetch
  const writes: string[] = []
  globalThis.fetch = async (input, init) => {
    const url = String(input)
    if (init?.method && init.method !== "GET") writes.push(`${init.method} ${url}`)
    if (url === "/api/setup/config") return Response.json(Object.fromEntries(Object.entries(config).map(([key, value]) => [key, { value, active: true }])))
    if (url === "/api/config/preference") return Response.json({})
    if (url === "/api/tailscale/status") return Response.json(status)
    return Response.json({ success: true })
  }
  resetConfigDraftForTests()
  const { createRoot } = await import("react-dom/client")
  const container = win.document.createElement("div") as unknown as HTMLElement
  win.document.body.append(container as never)
  const root = createRoot(container)
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  try {
    await run({
      container, writes,
      render: async (node) => {
        await act(async () => root.render(node))
        await settle()
        await settle()
      },
      settle,
      switchFor: (label) => {
        const input = container.querySelector(`input[role="switch"][aria-label="${label}"]`)
        assert.ok(input, `expected a ${label} switch`)
        return input as HTMLInputElement
      },
      text: () => container.textContent ?? "",
    })
  } finally {
    await act(async () => root.unmount())
    resetConfigDraftForTests()
    globalThis.fetch = oldFetch
    for (const [key, descriptor] of descriptors) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor)
      else Reflect.deleteProperty(globalThis, key)
    }
    win.close()
  }
}

test("a connected tailnet shows its address and can disconnect", async () => harness(
  { TAILSCALE_ENABLED: "true", TAILSCALE_HOSTNAME: "sentryusb-01", TAILSCALE_ACCEPT_ROUTES: "true" },
  {
    installed: true, enabled: true, service_enabled: true, service_active: true,
    backend_state: "Running", auth_url: null, hostname: "sentryusb-01",
    dns_name: "sentryusb-01.tailnet.ts.net", tailscale_ips: ["100.64.0.10"],
    online: true, version: "1.90.0", health: [], login_server: null,
    tailscale_hostname: "sentryusb-01", advertise_tags: [], accept_routes: true, accept_dns: false,
    enrollment_key_saved: false, error: null, connecting: false, action_error: null,
  },
  async (h) => {
    await h.render(createElement(TailscaleRows))
    assert.ok(h.text().includes("Connected"))
    assert.ok(h.text().includes("100.64.0.10"))
    assert.ok(h.text().includes("sentryusb-01.tailnet.ts.net"))
    assert.equal(h.switchFor("Tailscale VPN").checked, true)
    assert.equal(h.switchFor("Accept routes").checked, true)

    const disconnect = [...h.container.querySelectorAll("button")].find((button) => button.textContent === "Disconnect")!
    await act(async () => disconnect.click())
    await h.settle()
    assert.deepEqual(h.writes, ["POST /api/tailscale/disconnect"])
  },
))

test("a pending browser sign-in shows its link and can restart", async () => harness(
  { TAILSCALE_ENABLED: "true", TAILSCALE_LOGIN_SERVER: "https://headscale.example.com" },
  {
    installed: true, enabled: true, service_enabled: true, service_active: true,
    backend_state: "NeedsLogin", auth_url: "https://headscale.example.com/register/abc",
    hostname: "sentryusb", dns_name: null, tailscale_ips: [], online: false,
    version: "1.90.0", health: [], login_server: "https://headscale.example.com",
    tailscale_hostname: null, advertise_tags: [], accept_routes: false, accept_dns: false,
    enrollment_key_saved: false, error: null, connecting: false, action_error: null,
  },
  async (h) => {
    await h.render(createElement(TailscaleRows))
    assert.ok(h.text().includes("Sign in needed"))
    const link = h.container.querySelector('a[href="https://headscale.example.com/register/abc"]') as HTMLAnchorElement
    assert.ok(link)
    const restart = [...h.container.querySelectorAll("button")].find((button) => button.textContent === "Restart sign-in")!
    await act(async () => restart.click())
    await h.settle()
    assert.deepEqual(h.writes, ["POST /api/tailscale/connect"])
  },
))

test("typing the login server stages it without saving it yet", async () => harness(
  { TAILSCALE_ENABLED: "true" },
  {
    installed: false, enabled: true, service_enabled: false, service_active: false,
    backend_state: "", auth_url: null, hostname: null, dns_name: null, tailscale_ips: [],
    online: false, version: null, health: [], login_server: null, tailscale_hostname: null,
    advertise_tags: [], accept_routes: false, accept_dns: false, enrollment_key_saved: false,
    error: null, connecting: false, action_error: null,
  },
  async (h) => {
    await h.render(createElement(TailscaleRows))
    const input = h.container.querySelector('input[aria-label="Tailscale login server"]') as HTMLInputElement
    assert.ok(input)
    await act(async () => {
      Object.getOwnPropertyDescriptor(h.container.ownerDocument.defaultView!.HTMLInputElement.prototype, "value")!.set!.call(input, "https://headscale.example.com")
      input.dispatchEvent(new Event("input", { bubbles: true }))
    })
    await h.settle()
    assert.deepEqual(h.writes, [], "restart settings are staged, not saved")
    assert.equal(configDraft.getState().draft.TAILSCALE_LOGIN_SERVER, "https://headscale.example.com")
  },
))
