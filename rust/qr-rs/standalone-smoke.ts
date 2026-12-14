import assert from "node:assert/strict"
import { renderUnicodeCompact } from "../../packages/util/src/qr.ts"

const rust = await import("./adapter.ts")

const urls = ["http://192.0.2.1:4096", "https://pairing.example.test"]
const code = "example"
for (const [text, border] of [
  [`${urls[0]}/auth/connect/${code}`, 1],
  [JSON.stringify({ code, urls }), 2],
] as const) {
  const qr = rust.renderUnicodeCompact(text, { border })
  assert.equal(qr, renderUnicodeCompact(text, { border }))
  console.log(`Rust, border ${border}: ${qr.split("\n").length} matching rows`)
}
