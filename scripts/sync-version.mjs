// Copies the version from package.json into the Rust packages. npm runs it on `npm version`.
import { readFileSync, writeFileSync } from 'fs'
import { execFileSync } from 'child_process'

const { version } = JSON.parse(readFileSync('package.json', 'utf8'))
for (const file of ['src-tauri/Cargo.toml', 'src-tauri/core/Cargo.toml']) {
  const text = readFileSync(file, 'utf8')
  writeFileSync(file, text.replace(/^version = ".*"$/m, `version = "${version}"`))
}
execFileSync('cargo', ['update', '--manifest-path', 'src-tauri/Cargo.toml', '--workspace', '--offline'], { stdio: 'inherit' })
console.log(`Rust packages set to ${version}`)
