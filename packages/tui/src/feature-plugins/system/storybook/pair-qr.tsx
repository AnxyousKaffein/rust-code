import type { Plugin } from "@opencode/plugin/tui"
import { renderUnicodeCompact } from "@opencode/util/qr"
import { pathToFileURL } from "node:url"
import { createSignal } from "solid-js"
import { DialogPair } from "../../../component/dialog-pair"
import { useDialog } from "../../../ui/dialog"
import { errorMessage } from "../../../util/error"
import { useTerminalDimensions } from "../../../util/terminal-dimensions"
import { StoryFooter } from "./footer"
import type { Story } from "./index"

const server = {
  info: async () => ({
    version: "fixture",
    pid: 0,
    paths: { tmp: "/tmp" },
    urls: ["http://192.0.2.1:4096", "https://pairing.example.test"],
  }),
  pair: async () => ({ code: "example", expires_in: 300 }),
}

function PairQrStory(props: { context: Plugin.Context }) {
  const dimensions = useTerminalDimensions()
  const dialog = useDialog()
  const theme = props.context.theme
  const [status, setStatus] = createSignal("Open any renderer with the same fixture links.")
  const open = (name: string, renderQr?: typeof renderUnicodeCompact) => {
    setStatus(name)
    dialog.replace(() => <DialogPair server={server} renderQr={renderQr} />)
  }
  const commands = [
    { bind: "t", title: "TypeScript", group: "Storybook", run: () => open("TypeScript", renderUnicodeCompact) },
    { bind: "c", title: "Build renderer", group: "Storybook", run: () => open("Build renderer") },
    {
      bind: "n",
      title: "Rust",
      group: "Storybook",
      async run() {
        const path = process.env.OPENCODE_STORY_QR_ADAPTER
        if (!path) return setStatus("Set OPENCODE_STORY_QR_ADAPTER to the staged adapter.ts under node_modules.")
        try {
          const adapter: { renderUnicodeCompact?: typeof renderUnicodeCompact } = await import(pathToFileURL(path).href)
          if (typeof adapter.renderUnicodeCompact !== "function") return setStatus("Adapter has no QR renderer.")
          open("Rust (N-API)", adapter.renderUnicodeCompact)
        } catch (error) {
          setStatus(errorMessage(error))
        }
      },
    },
    {
      bind: "escape",
      title: "Back",
      group: "Storybook",
      run: () => props.context.ui.router.navigate({ type: "plugin", name: "storybook" }),
    },
  ]
  props.context.keymap.layer(() => ({ commands }))

  return (
    <box width={dimensions().width} height={dimensions().height} backgroundColor={theme.background.base}>
      <box flexGrow={1} />
      <StoryFooter
        context={props.context}
        title="storybook / pairing QR"
        details={[`${dimensions().width} × ${dimensions().height}`]}
        status={status()}
        controls={commands.map((entry) => ({ shortcut: entry.bind, label: entry.title }))}
      />
    </box>
  )
}

export const pairQrStory: Story = {
  id: "pair-qr",
  title: "Pairing QR: TypeScript and Rust",
  render: (context) => <PairQrStory context={context} />,
}
