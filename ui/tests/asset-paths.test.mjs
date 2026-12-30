import assert from 'node:assert/strict'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { build } from 'vite'

// The server answers every UI route with the same index, also /a/b/c. A
// relative asset path would resolve to /a/b/assets/... there and be a 404.
test('the built index references its assets by absolute path', async () => {
  const outDir = await mkdtemp(join(tmpdir(), 'speichr-ui-'))
  try {
    await build({ logLevel: 'silent', build: { outDir, emptyOutDir: true } })

    const index = await readFile(join(outDir, 'index.html'), 'utf8')
    const references = [...index.matchAll(/(?:src|href)="([^"]*assets\/[^"]*)"/g)].map((m) => m[1])

    assert.notEqual(references.length, 0, 'the index references no assets')
    for (const reference of references) {
      assert.ok(reference.startsWith('/assets/'), `${reference} is not an absolute asset path`)
    }
  } finally {
    await rm(outDir, { recursive: true, force: true })
  }
})
