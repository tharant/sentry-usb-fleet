import assert from 'node:assert/strict'
import test from 'node:test'
import { act, createElement } from 'react'
import { Window } from 'happy-dom'
import { ApiTokensSection } from './ApiTokensSection.tsx'

const TOKEN = 'sut_' + '0123456789abcdef'.repeat(4)

async function mount(run: (container: HTMLElement) => Promise<void>) {
  const win = new Window({ url: 'http://localhost/settings' })
  const descriptors = ['window', 'document', 'navigator', 'IS_REACT_ACT_ENVIRONMENT'].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const)
  for (const [key, value] of Object.entries({ window: win, document: win.document, navigator: win.navigator, IS_REACT_ACT_ENVIRONMENT: true })) Object.defineProperty(globalThis, key, { configurable: true, value })
  const { createRoot } = await import('react-dom/client')
  const container = win.document.createElement('div')
  win.document.body.append(container)
  const root = createRoot(container)
  try { await act(async () => root.render(createElement(ApiTokensSection))); await run(container as unknown as HTMLElement) }
  finally {
    await act(async () => root.unmount())
    for (const [key, descriptor] of descriptors) { if (descriptor) Object.defineProperty(globalThis, key, descriptor); else Reflect.deleteProperty(globalThis, key) }
    win.close()
  }
}

function button(container: HTMLElement, text: string) {
  const found = [...container.querySelectorAll('button')].find(b => b.textContent?.trim() === text)
  assert.ok(found, `button "${text}" not found in: ${container.textContent}`)
  return found!
}

test('a new token is shown once and is gone after closing', async () => {
  const originalFetch = globalThis.fetch
  let tokens: { id: string; name: string; createdAt: number; lastUsedAt: number | null }[] = []
  const posts: unknown[] = []
  globalThis.fetch = async (input, init) => {
    const url = String(input)
    if (url === '/api/auth/tokens' && init?.method === 'POST') {
      const body = JSON.parse(String(init.body))
      posts.push(body)
      tokens = [{ id: 'abcd1234', name: body.name, createdAt: 1764800000, lastUsedAt: null }]
      return Response.json({ id: 'abcd1234', name: body.name, createdAt: 1764800000, token: TOKEN }, { status: 201 })
    }
    if (url === '/api/auth/tokens') return Response.json({ authRequired: true, tokens })
    throw new Error(`unexpected ${url}`)
  }
  try { await mount(async container => {
    assert.ok(container.textContent!.includes('plain HTTP'), 'warns that tokens travel unencrypted')
    const name = container.querySelector<HTMLInputElement>('input[aria-label="Token name"]')!
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(name), 'value')!.set!
      setter.call(name, 'Shortcuts')
      name.dispatchEvent(new (name.ownerDocument.defaultView as unknown as typeof globalThis).Event('input', { bubbles: true }))
    })
    await act(async () => button(container, 'Create token').click())
    assert.deepEqual(posts, [{ name: 'Shortcuts' }])
    assert.ok(container.textContent!.includes(TOKEN), 'plaintext shown right after creation')
    assert.ok(container.textContent!.includes("won't be shown again"))
    assert.ok(container.querySelector('button[aria-label="Revoke Shortcuts"]'), 'listed')
    await act(async () => button(container, 'Done').click())
    assert.ok(!container.textContent!.includes(TOKEN), 'plaintext hidden after closing')
    assert.ok(container.querySelector('button[aria-label="Revoke Shortcuts"]'), 'still listed')
  }) } finally { globalThis.fetch = originalFetch }
})

test('revoking removes the token from the list', async () => {
  const originalFetch = globalThis.fetch
  let tokens = [{ id: 'abcd1234', name: 'Shortcuts', createdAt: 1764800000, lastUsedAt: 1764803600 }]
  const deletes: string[] = []
  globalThis.fetch = async (input, init) => {
    const url = String(input)
    if (init?.method === 'DELETE') { deletes.push(url); tokens = []; return new Response(null, { status: 204 }) }
    return Response.json({ authRequired: true, tokens })
  }
  try { await mount(async container => {
    assert.ok(container.textContent!.includes('Last used'))
    await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="Revoke Shortcuts"]')!.click())
    assert.deepEqual(deletes, ['/api/auth/tokens/abcd1234'])
    assert.equal(container.querySelector('button[aria-label="Revoke Shortcuts"]'), null)
  }) } finally { globalThis.fetch = originalFetch }
})

test('without a web login the section explains why tokens are not needed', async () => {
  const originalFetch = globalThis.fetch
  globalThis.fetch = async () => Response.json({ authRequired: false, tokens: [] })
  try { await mount(async container => {
    assert.ok(container.textContent!.includes('Set a web username and password first'))
    assert.ok(![...container.querySelectorAll('button')].some(b => b.textContent?.trim() === 'Create token'))
  }) } finally { globalThis.fetch = originalFetch }
})
