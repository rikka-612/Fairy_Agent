// The upstream release can reposition the OS pointer. Build both desktop
// targets from the same pinned source with Fairy's overlay transport.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const scripts = fileURLToPath(new URL('.', import.meta.url))
const root = resolve(scripts, '../src-tauri')
const dest = join(root, 'cua')
const target = join(root, 'target/cua-driver')
const revision = 'fb3fb6b9a05ac64c9a3775e226814aab2718a0c9'
const win = process.platform === 'win32'
const binary = win ? 'cua-driver.exe' : 'cua-driver'
const installed = join(dest, 'fairy-' + binary)
const patches = [join(scripts, 'cua-pointer.patch')]
if (win) patches.push(join(scripts, 'cua-win-uia.patch'))

const hash = createHash('sha256').update(revision).update(process.arch)
for (const patch of patches) hash.update(readFileSync(patch))
const stamp = join(target, 'fairy-build')
const key = hash.digest('hex')
if ([installed, join(dest, 'LICENSE'), join(dest, 'THIRD_PARTY_NOTICES.md'), stamp].every(existsSync)
    && readFileSync(stamp, 'utf8') === key) process.exit(0)

mkdirSync(target, { recursive: true })
const src = mkdtempSync(join(target, 'src-'))
const paths = ['libs/cua-driver/rust', 'libs/cua/skills', 'libs/cua/crates/cua-agent-setup',
  'libs/cua/crates/cua-home', 'libs/cua/crates/cua-telemetry',
  'libs/cua/crates/cua-teleport/src/ux', 'libs/images/sandbox-images.json']
const run = (cmd, args, cwd = src) => execFileSync(cmd, args, { cwd, stdio: 'inherit' })
if (process.argv[2]) {
  // Export only the pinned files, independent of the checkout's local edits.
  run('git', ['-c', 'core.autocrlf=false', '--work-tree=' + src, 'restore',
    '--source=' + revision, '--worktree', '--', 'LICENSE.md', 'libs/cua/Cargo.toml', ...paths], resolve(process.argv[2]))
  run('git', ['init', '-q'])
} else {
  run('git', ['clone', '--config', 'core.autocrlf=false', '--depth', '1', '--filter=blob:none',
    '--sparse', '--branch', 'cua-driver-rs-v0.73.7', 'https://github.com/trycua/cua.git', '.'])
  if (execFileSync('git', ['rev-parse', 'HEAD'], { cwd: src, encoding: 'utf8' }).trim() !== revision)
    throw Error('Unexpected Cua source revision')
  run('git', ['sparse-checkout', 'set', '--skip-checks', ...paths])
}
for (const patch of patches) run('git', ['apply', '--ignore-space-change', patch])
const driver = join(src, 'libs/cua-driver/rust')
run('cargo', ['build', '--locked', '--release', '-p', 'cua-driver', '--bin', 'cua-driver', '--target-dir', target], driver)
mkdirSync(dest, { recursive: true })
copyFileSync(join(src, 'LICENSE.md'), join(dest, 'LICENSE'))
copyFileSync(join(driver, 'THIRD_PARTY_NOTICES.md'), join(dest, 'THIRD_PARTY_NOTICES.md'))
copyFileSync(join(target, 'release', binary), installed)
writeFileSync(stamp, key)
