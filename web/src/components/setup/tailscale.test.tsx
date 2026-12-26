import assert from "node:assert/strict"
import test from "node:test"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"
import { Window } from "happy-dom"
import { NetworkStep } from "./steps/NetworkStep.tsx"
import { ReviewStep } from "./steps/ReviewStep.tsx"
import {
  TAILSCALE_AUTH_KEY_KEY,
  TAILSCALE_ENABLED_KEY,
  TAILSCALE_LOGIN_SERVER_KEY,
  tailscaleAuthKeyError,
  tailscaleEnabled,
  tailscaleHostnameError,
  tailscaleLoginServerError,
  tailscaleTagsError,
} from "./tailscale.ts"
import { getStepError } from "@/lib/setup/validation"

function render(markup: string, run: (document: Document) => void) {
  const win = new Window()
  try {
    win.document.body.innerHTML = markup
    run(win.document as unknown as Document)
  } finally { win.close() }
}

function networkStep(data: Record<string, string>) {
  return renderToStaticMarkup(createElement(NetworkStep, {
    data, onChange() {}, onBatchChange() {}, setupAlreadyFinished: false,
  }))
}

test("Tailscale validation matches the Pi's rules", () => {
  assert.equal(tailscaleEnabled({}), false)
  assert.equal(tailscaleEnabled({ [TAILSCALE_ENABLED_KEY]: "true" }), true)
  assert.equal(tailscaleEnabled({ [TAILSCALE_ENABLED_KEY]: " false " }), false)

  assert.equal(tailscaleLoginServerError({}), null)
  assert.equal(tailscaleLoginServerError({ [TAILSCALE_LOGIN_SERVER_KEY]: "https://headscale.example.com" }), null)
  assert.equal(tailscaleLoginServerError({ [TAILSCALE_LOGIN_SERVER_KEY]: "http://headscale.local:8080/" }), null)
  assert.match(tailscaleLoginServerError({ [TAILSCALE_LOGIN_SERVER_KEY]: "headscale.local" })!, /start with http/)
  assert.match(tailscaleLoginServerError({ [TAILSCALE_LOGIN_SERVER_KEY]: "https://" })!, /host name/)
  assert.match(tailscaleLoginServerError({ [TAILSCALE_LOGIN_SERVER_KEY]: "https://user@headscale.example.com" })!, /single/)

  assert.equal(tailscaleHostnameError({ TAILSCALE_HOSTNAME: "sentryusb-01" }), null)
  assert.match(tailscaleHostnameError({ TAILSCALE_HOSTNAME: "bad_name" })!, /letters, numbers and hyphens/)

  assert.equal(tailscaleAuthKeyError({ [TAILSCALE_AUTH_KEY_KEY]: "tskey-auth-abc123" }), null)
  assert.match(tailscaleAuthKeyError({ [TAILSCALE_AUTH_KEY_KEY]: "key with space" })!, /single key/)

  assert.equal(tailscaleTagsError({ TAILSCALE_ADVERTISE_TAGS: "tag:sentryusb, tag:pi" }), null)
  assert.match(tailscaleTagsError({ TAILSCALE_ADVERTISE_TAGS: "sentryusb" })!, /tag:name/)

  assert.match(getStepError(2, { [TAILSCALE_LOGIN_SERVER_KEY]: "bad" }, true, true)!, /Tailscale Login Server/)
})

test("Network step shows the Tailscale fields only when joining", () => {
  render(networkStep({}), (document) => {
    const toggle = document.querySelector('input[aria-label="Enable Tailscale"]') as HTMLInputElement
    assert.ok(toggle)
    assert.equal(toggle.checked, false)
    assert.equal(document.querySelector('input[placeholder="https://controlplane.tailscale.com"]'), null)
    assert.match(document.body.textContent ?? "", /Tailscale/)
  })

  render(networkStep({
    [TAILSCALE_ENABLED_KEY]: "true",
    TAILSCALE_HOSTNAME: "sentryusb-02",
    [TAILSCALE_LOGIN_SERVER_KEY]: "https://headscale.example.com",
    TAILSCALE_AUTH_KEY: "tskey-auth-abc123",
  }), (document) => {
    assert.ok(document.querySelector('input[placeholder="https://controlplane.tailscale.com"]'))
    assert.ok(document.querySelector('input[placeholder="tag:sentryusb"]'))
    const warnings = document.querySelectorAll('[role="alert"]')
    assert.equal(warnings.length, 0)
    assert.match(document.body.textContent ?? "", /Any device on your tailnet can reach this Pi/)
  })

  render(networkStep({
    [TAILSCALE_ENABLED_KEY]: "true",
    [TAILSCALE_LOGIN_SERVER_KEY]: "headscale.local",
    TAILSCALE_HOSTNAME: "bad_name",
    TAILSCALE_ADVERTISE_TAGS: "not-a-tag",
  }), (document) => {
    const alerts = [...document.querySelectorAll('[role="alert"]')].map((node) => node.textContent)
    assert.equal(alerts.length, 3)
    assert.ok(alerts.some((text) => /Tailscale Login Server/.test(text!)))
    assert.ok(alerts.some((text) => /Tailscale Hostname/.test(text!)))
    assert.ok(alerts.some((text) => /Tailscale tags/.test(text!)))
  })
})

test("Review lists Tailscale and hides the one-time auth key", () => {
  const markup = renderToStaticMarkup(createElement(ReviewStep, {
    data: {
      [TAILSCALE_ENABLED_KEY]: "true",
      TAILSCALE_HOSTNAME: "sentryusb-01",
      [TAILSCALE_LOGIN_SERVER_KEY]: "https://headscale.example.com",
      [TAILSCALE_AUTH_KEY_KEY]: "tskey-auth-supersecret",
      TAILSCALE_ACCEPT_ROUTES: "true",
    },
    onChange() {}, onBatchChange() {}, setupAlreadyFinished: false,
  }))
  assert.doesNotMatch(markup, /supersecret/)
  render(markup, (document) => {
    assert.match(document.body.textContent ?? "", /TAILSCALE_AUTH_KEY\s*••••••••/)
    assert.match(document.body.textContent ?? "", /Tailscale/)
    const section = [...document.querySelectorAll("h4")].find((node) => node.textContent === "Tailscale")
    assert.ok(section)
  })
})
