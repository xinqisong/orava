import assert from 'node:assert/strict'
import { after, test } from 'node:test'
import { createServer } from 'vite'

const server = await createServer({
  cacheDir: '../node_modules/.vite-clips-race',
  server: { middlewareMode: true, hmr: false },
})
after(() => server.close())
const { useClipsStore: store } = await server.ssrLoadModule('/stores/clips.ts')
const { commands } = await server.ssrLoadModule('/lib/ipc.ts')
const filter = { query: '', kind: null, pinnedOnly: false }
const item = { id: 'a', pinned: false, sensitive: false }
const page = { items: [item], nextCursor: { id: 'a' } }

async function seed() {
  commands.clipsPage = async () => page
  await store.getState().refresh(filter)
}

test('late first page cannot restore a deleted clip', async () => {
  await seed()
  const pending = Promise.withResolvers()
  commands.clipsPage = () => pending.promise
  const request = store.getState().refresh(filter)
  store.getState().applyRemoved(item.id)
  pending.resolve(page)
  await request
  assert.deepEqual(store.getState().ids, [])
  assert.equal(store.getState().byId.a, undefined)
  assert.equal(store.getState().loading, false)
})

test('late search cannot overwrite a new pin', async () => {
  await seed()
  const pending = Promise.withResolvers()
  commands.clipsSearch = () => pending.promise
  const request = store.getState().refresh({ ...filter, query: 'a' })
  store.getState().applyUpdated(item.id, true, false)
  pending.resolve([item])
  await request
  assert.equal(store.getState().byId.a.pinned, true)
})

test('events for unseen ids invalidate pagination and allow retry from the same cursor', async () => {
  for (const update of [false, true]) {
    await seed()
    const pending = Promise.withResolvers()
    commands.clipsPage = () => pending.promise
    const request = store.getState().loadMore(filter)
    if (update) store.getState().applyUpdated('b', true, false)
    else store.getState().applyRemoved('b')
    pending.resolve({ items: [{ ...item, id: 'b' }], nextCursor: null })
    await request
    assert.deepEqual(store.getState().ids, ['a'])
    assert.equal(store.getState().loadingMore, false)
    assert.deepEqual(store.getState().nextCursor, page.nextCursor)
    commands.clipsPage = async () => ({ items: [{ ...item, id: 'c' }], nextCursor: null })
    await store.getState().loadMore(filter)
    assert.deepEqual(store.getState().ids, ['a', 'c'])
  }
})

test('initial load keeps skeleton only when a follow-up refresh is queued', async () => {
  store.setState({
    ids: [],
    byId: {},
    nextCursor: null,
    initialized: false,
    refreshing: false,
    loading: true,
    loadingMore: false,
    error: null,
  })
  const pending = Promise.withResolvers()
  commands.clipsPage = () => pending.promise
  const request = store.getState().refresh(filter)
  assert.equal(store.getState().loading, true)
  store.getState().invalidateRequests(true)
  assert.equal(store.getState().loading, true)
  assert.equal(store.getState().refreshing, false)
  store.getState().invalidateRequests()
  assert.equal(store.getState().loading, false)
  pending.resolve(page)
  await request
  assert.deepEqual(store.getState().ids, [])
  assert.equal(store.getState().initialized, false)
})
