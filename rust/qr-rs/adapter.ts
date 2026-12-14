import binding from "./index.cjs"

type TerminalOptions = { border?: number }
type SvgOptions = TerminalOptions & { blackColor?: string; whiteColor?: string }

const native: {
  encode(text: string): boolean[][]
  renderSVG(text: string, options: SvgOptions): string
  renderUnicodeCompact(text: string, options: TerminalOptions): string
} = binding

export const encode = native.encode

export function renderSVG(text: string, options: SvgOptions = {}) {
  const border = readBorder(text, options)
  const whiteColor = readColor(options.whiteColor ?? "white")
  const blackColor = readColor(options.blackColor ?? "black")
  return native.renderSVG(text, { border, whiteColor, blackColor })
}

export function renderUnicodeCompact(text: string, options: TerminalOptions = {}) {
  return native.renderUnicodeCompact(text, { border: readBorder(text, options) })
}

function readBorder(text: string, options: TerminalOptions) {
  // The original rejects oversized UTF-8 before accessing any options.
  const bytes = new TextEncoder().encode(text).length
  if (bytes > 2953) throw new RangeError(`Text is too long for a QR Code: ${bytes} bytes`)
  const border = options.border ?? 1
  if (!Number.isInteger(border) || border < 0) throw new RangeError("Invalid array length")
  // Only borders near the array length limit need the actual symbol width. Ordinary calls encode once, in Rust.
  if (2 * border + 177 > 0xffff_ffff && 2 * border + native.encode(text).length > 0xffff_ffff)
    throw new RangeError("Invalid array length")
  return border
}

function readColor(value: unknown) {
  if (typeof value !== "string") throw new TypeError("value.replaceAll is not a function")
  return value
}
