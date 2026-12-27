#!/usr/bin/env node
// Writes the version of a release into Cargo.toml and Cargo.lock. The program and both packages read it from there.
//   node scripts/set-version.mjs 1.0.0
import { readFileSync, writeFileSync } from 'node:fs'

const version = process.argv[2]
if (!/^\d+\.\d+\.\d+(-(alpha|beta)\.\d+)?$/.test(version ?? '')) throw new Error(`Invalid version '${version}'.`)

for (const path of ['Cargo.toml', 'Cargo.lock']) {
  const text = readFileSync(path, 'utf8')
  const line = /(name = "forma"\nversion = ")[^"]*/
  // Fails loudly when the file no longer has the line, rather than releasing a stale version.
  if (!line.test(text)) throw new Error(`${path}: nothing matches ${line}`)
  writeFileSync(path, text.replace(line, `$1${version}`))
}
console.log(`version ${version}`)
