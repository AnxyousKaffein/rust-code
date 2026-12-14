import assert from "node:assert/strict"
import { test } from "node:test"
import { renderSVG, renderUnicodeCompact } from "./adapter.ts"

test("renderers honor inherited options", () => {
  class Options {
    get border() {
      return 4
    }
  }
  const options = new Options()
  assert.match(renderSVG("hello", options), /viewBox="0 0 290 290"/)
  assert.equal(renderUnicodeCompact("hello", options).split("\n", 1)[0].length, 29)
})

test("an invalid border throws before an SVG color getter runs", () => {
  const options = {
    border: -1,
    get whiteColor() {
      throw new Error("getter ran")
    },
  }
  assert.throws(() => renderSVG("hello", options), { name: "RangeError", message: "Invalid array length" })
})

test("oversized UTF-8 throws before either renderer reads the border", () => {
  const options = {
    get border() {
      throw new Error("getter ran")
    },
  }
  const text = "é".repeat(1477)
  const expected = { name: "RangeError", message: "Text is too long for a QR Code: 2954 bytes" }
  assert.throws(() => renderSVG(text, options), expected)
  assert.throws(() => renderUnicodeCompact(text, options), expected)
})

test("SVG reads only its options, in order and once each", () => {
  const reads = []
  const options = {
    get border() {
      reads.push("border")
      return 0
    },
    get whiteColor() {
      reads.push("whiteColor")
      return "&"
    },
    get blackColor() {
      reads.push("blackColor")
      return '"'
    },
    get unused() {
      throw new Error("getter ran")
    },
  }
  const svg = renderSVG("hello", options)
  assert.match(svg, /<rect fill="&amp;"/)
  assert.match(svg, /<path fill="&quot;"/)
  assert.deepEqual(reads, ["border", "whiteColor", "blackColor"])
})
