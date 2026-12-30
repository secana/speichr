// Prints the SBOM (CycloneDX) of the npm packages in the built UI.
//
// It lists the packages whose modules Vite puts into the bundle, and the
// dependencies of the UI itself: `vue` only passes on the code of its parts, so
// Vite shortens it away, but advisories name it. The dependency tree is no
// substitute: it also names what is only needed for a build, such as the
// template compiler of Vue.
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { build } from 'vite'

const root = fileURLToPath(new URL('..', import.meta.url))
const PACKAGE_DIRECTORY = /^.*\/node_modules\/(?:@[^/]+\/)?[^/]+(?=\/)/

const readPackage = (directory) => JSON.parse(readFileSync(`${directory}/package.json`, 'utf8'))

const ui = readPackage(root)
const { output } = await build({ root, logLevel: 'error', build: { write: false } })
const bundled = output
  .filter((file) => file.type === 'chunk')
  .flatMap((chunk) => Object.keys(chunk.modules))
  .map((module) => module.match(PACKAGE_DIRECTORY)?.[0])
  .filter(Boolean)
const direct = Object.keys(ui.dependencies).map((name) => `${root}node_modules/${name}`)
const directories = new Set([...bundled, ...direct])

const component = ({ name, version, license }, type) => {
  const purl = `pkg:npm/${name.replace('@', '%40')}@${version}`
  return {
    'bom-ref': purl,
    type,
    name,
    version,
    ...(license && { licenses: [{ license: { id: license } }] }),
    purl,
  }
}

const sbom = {
  bomFormat: 'CycloneDX',
  specVersion: '1.5',
  version: 1,
  metadata: { component: component(ui, 'application') },
  components: [...directories].sort().map((directory) => component(readPackage(directory), 'library')),
}
console.log(JSON.stringify(sbom, null, 2))
