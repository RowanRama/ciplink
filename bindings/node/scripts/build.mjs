// Builds the addon (crates/ciplink-node, feature "addon") with the napi CLI into native/, then the TypeScript into
// dist/. `--release` for an optimized addon, `--target <triple>` for another target (the release workflow's matrix).
//
// windows-gnu Rust (MinGW) links napi against libnode.dll, which a Windows Node install does not ship. The addon
// resolves every N-API symbol at run time, so any DLL that exports them will do: without LIBNODE_PATH this copies
// the running node.exe to target/libnode/libnode.dll and points LIBNODE_PATH there, and names the addon as the
// MSVC one the loader looks for in an ordinary (MSVC-built) Node. MSVC, Linux and macOS need nothing.
import { execFileSync } from 'node:child_process'
import { copyFileSync, existsSync, mkdirSync, renameSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(dirname(fileURLToPath(import.meta.url)))
const repo = join(here, '..', '..')
const args = process.argv.slice(2)

const target = args.includes('--target') ? args[args.indexOf('--target') + 1] : ''
const host = execFileSync('rustc', ['-vV'], { encoding: 'utf8' }).match(/^host: (\S+)/m)[1]
const gnu = !target && host.endsWith('windows-gnu')
if (gnu && !process.env.LIBNODE_PATH) {
  const dir = join(repo, 'target', 'libnode')
  mkdirSync(dir, { recursive: true })
  const dll = join(dir, 'libnode.dll')
  if (!existsSync(dll)) copyFileSync(process.execPath, dll)
  process.env.LIBNODE_PATH = dir
}

const node = (script, scriptArgs) => execFileSync(process.execPath, [script, ...scriptArgs], { cwd: here, stdio: 'inherit' })
node(join(here, 'node_modules', '@napi-rs', 'cli', 'dist', 'cli.js'), [
  'build', '--platform',
  '--manifest-path', join(repo, 'crates', 'ciplink-node', 'Cargo.toml'),
  '--package-json-path', join(here, 'package.json'),
  '--features', 'addon',
  '--output-dir', 'native',
  '--js', 'index.js',
  '--dts', 'index.d.ts',
  ...args,
])
if (gnu) renameSync(join(here, 'native', 'ciplink.win32-x64-gnu.node'), join(here, 'native', 'ciplink.win32-x64-msvc.node'))
node(join(here, 'node_modules', 'typescript', 'bin', 'tsc'), ['-p', '.'])
