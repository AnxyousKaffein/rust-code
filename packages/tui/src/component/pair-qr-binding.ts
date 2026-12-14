import { renderUnicodeCompact } from "@opencode/util/qr"

// The opt-in Bun CLI build replaces this legacy module with the bundled Rust loader.
export default async function loadPairQr() {
  return renderUnicodeCompact
}
