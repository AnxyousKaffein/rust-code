import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { once } from "node:events"
import { existsSync } from "node:fs"
import { mkdir, mkdtemp, readFile, realpath, rm, symlink, writeFile } from "node:fs/promises"
import { Agent, request } from "node:http"
import type { IncomingMessage } from "node:http"
import { devNull, hostname, tmpdir } from "node:os"
import path from "node:path"
import { createInterface } from "node:readline"
import { text } from "node:stream/consumers"

// Pass an optional replay mode, then a candidate command. No command means TypeScript.
const cli = path.resolve(import.meta.dir, "../packages/cli")
const fsList = Bun.argv[2] === "--fs-list"
const fsReadFind = Bun.argv[2] === "--fs-read-find"
const vcsShells = Bun.argv[2] === "--vcs-shells"
const vcsDiff = Bun.argv[2] === "--vcs-diff"
const location = Bun.argv[2] === "--location"
const event = Bun.argv[2] === "--event"
const sessionActive = Bun.argv[2] === "--session-active"
const sessionAdmission = Bun.argv[2] === "--session-admission"
const startup = Bun.argv[2] === "--startup"
const sessionInterrupt = Bun.argv[2] === "--session-interrupt"
const sessionTools = Bun.argv[2] === "--session-tools"
const sessionEvents = Bun.argv[2] === "--session-events"
const sessionShell = Bun.argv[2] === "--session-shell"
const sessionShellBackground = Bun.argv[2] === "--session-shell-background"
const sessionSubagent = Bun.argv[2] === "--session-subagent"
const sessionWrite = Bun.argv[2] === "--session-write"
const sessionAttach = Bun.argv[2] === "--session-attach"
const sessionEdit = Bun.argv[2] === "--session-edit"
const sessionGlob = Bun.argv[2] === "--session-glob"
const sessionGrep = Bun.argv[2] === "--session-grep"
const sessionAttachMedia = Bun.argv[2] === "--session-attach-media"
const sessionPatch = Bun.argv[2] === "--session-patch"
const sessionSkill = Bun.argv[2] === "--session-skill"
const sessionPermission = Bun.argv[2] === "--session-permission"
const permissionInteractive = Bun.argv[2] === "--permission-interactive"
const sessionAttachSkills = Bun.argv[2] === "--session-attach-skills"
const sessionAttachAv = Bun.argv[2] === "--session-attach-av"
const sessionMessages = Bun.argv[2] === "--session-messages"
const sessionInboxOps = Bun.argv[2] === "--session-inbox-ops"
const sessionMessageGet = Bun.argv[2] === "--session-message-get"
const sessionSynthetic = Bun.argv[2] === "--session-synthetic"
const sessionShellUser = Bun.argv[2] === "--session-shell-user"
const sessionSkillActivate = Bun.argv[2] === "--session-skill-activate"
const sessionCommand = Bun.argv[2] === "--session-command"
const sessionContext = Bun.argv[2] === "--session-context"
const sessionBackground = Bun.argv[2] === "--session-background"
const sessionGenerate = Bun.argv[2] === "--session-generate"
const sessionSwitch = Bun.argv[2] === "--session-switch"
const sessionRemove = Bun.argv[2] === "--session-remove"
const sessionMove = Bun.argv[2] === "--session-move"
const sessionCompact = Bun.argv[2] === "--session-compact"
const sessionList = Bun.argv[2] === "--session-list"
const sessionFork = Bun.argv[2] === "--session-fork"
const sessionDiff = Bun.argv[2] === "--session-diff"
const sessionLog = Bun.argv[2] === "--session-log"
const sessionViewEnv = Bun.argv[2] === "--session-view-env"
const sessionTransfer = Bun.argv[2] === "--session-transfer"
const fsWrite = Bun.argv[2] === "--fs-write"
const shellGroup = Bun.argv[2] === "--shell-group"
const sessionInstructions = Bun.argv[2] === "--session-instructions"
const generateText = Bun.argv[2] === "--generate-text"
const configUpdate = Bun.argv[2] === "--config-update"
const projectUpdate = Bun.argv[2] === "--project-update"
const pushSession = Bun.argv[2] === "--push-session"
const spaceSubscribe = Bun.argv[2] === "--space-subscribe"
const pairingMode = Bun.argv[2] === "--pairing"
const artifactsMode = Bun.argv[2] === "--artifacts"
const ptySnapshot = Bun.argv[2] === "--pty-snapshot"
const artifactUpdated = Bun.argv[2] === "--artifact-updated"
const pluginInventory = Bun.argv[2] === "--plugin-inventory"
const pluginUpdated = Bun.argv[2] === "--plugin-updated"
const pluginPackage = Bun.argv[2] === "--plugin-package"
const pluginOps = Bun.argv[2] === "--plugin-ops"
const pluginExec = Bun.argv[2] === "--plugin-exec"
const pluginHooks = Bun.argv[2] === "--plugin-hooks"
const pluginCommand = Bun.argv[2] === "--plugin-command"
const pluginSessionHost = Bun.argv[2] === "--plugin-session"
const pluginSessionOps = Bun.argv[2] === "--plugin-session-ops"
const pluginSessionGmc = Bun.argv[2] === "--plugin-session-gmc"
const pluginAgent = Bun.argv[2] === "--plugin-agent"
const pluginModel = Bun.argv[2] === "--plugin-model"
const pluginProvider = Bun.argv[2] === "--plugin-provider"
const pluginVcs = Bun.argv[2] === "--plugin-vcs"
const pluginSkill = Bun.argv[2] === "--plugin-skill"
const pluginReference = Bun.argv[2] === "--plugin-reference"
const pluginIntegration = Bun.argv[2] === "--plugin-integration"
const pluginPermission = Bun.argv[2] === "--plugin-permission"
const pluginRpc = Bun.argv[2] === "--plugin-rpc"
const pluginMcp = Bun.argv[2] === "--plugin-mcp"
const pluginWebsearch = Bun.argv[2] === "--plugin-websearch"
const pluginWorktree = Bun.argv[2] === "--plugin-worktree"
const pluginAisdk = Bun.argv[2] === "--plugin-aisdk"
const pluginAisdkLanguage = Bun.argv[2] === "--plugin-aisdk-language"
const pluginAisdkBuild = Bun.argv[2] === "--plugin-aisdk-build"
const pluginPush = Bun.argv[2] === "--plugin-push"
const pluginCredential = Bun.argv[2] === "--plugin-credential"
const pluginAutomation = Bun.argv[2] === "--plugin-automation"
const pluginTerminal = Bun.argv[2] === "--plugin-terminal"
const pluginGenerate = Bun.argv[2] === "--plugin-generate"
const pluginArtifactDomain = Bun.argv[2] === "--plugin-artifact-domain"
const pluginNpm = Bun.argv[2] === "--plugin-npm"
const pluginNpmReify = Bun.argv[2] === "--plugin-npm-reify"
const pluginNpmDeps = Bun.argv[2] === "--plugin-npm-deps"
const pluginNpmGit = Bun.argv[2] === "--plugin-npm-git"
const pluginNpmGitSemver = Bun.argv[2] === "--plugin-npm-git-semver"
const pluginNpmGitPath = Bun.argv[2] === "--plugin-npm-git-path"
const pluginPushSend = Bun.argv[2] === "--plugin-push-send"
const pluginArtifactPublish = Bun.argv[2] === "--plugin-artifact-publish"
const ptyVt = Bun.argv[2] === "--pty-vt"
const ptyVtEdit = Bun.argv[2] === "--pty-vt-edit"
const ptyAttach = Bun.argv[2] === "--pty-attach"
const ptyColor = Bun.argv[2] === "--pty-color"
const machineLink = Bun.argv[2] === "--machine-link"
const machineLinkHandshake = Bun.argv[2] === "--machine-link-handshake"
const machineUpdateRpc = Bun.argv[2] === "--machine-update-rpc"
const machineMux = Bun.argv[2] === "--machine-mux"
const machineFile = Bun.argv[2] === "--machine-file"
const machineFileTicket = Bun.argv[2] === "--machine-file-ticket"
const jobGroup = Bun.argv[2] === "--job-group"
const secretMigration = Bun.argv[2] === "--secret-migration"
const skillFileWatch = Bun.argv[2] === "--skill-file-watch"
const vcsInitMode = Bun.argv[2] === "--vcs-init"
const locationReload = Bun.argv[2] === "--location-reload"
const websearchMode = Bun.argv[2] === "--websearch"
const blobGroup = Bun.argv[2] === "--blob-group"
const credentialGroup = Bun.argv[2] === "--credential-group"
const debugGroup = Bun.argv[2] === "--debug-group"
const worktreeList = Bun.argv[2] === "--worktree-list"
const mediaGet = Bun.argv[2] === "--media-get"
const voiceModels = Bun.argv[2] === "--voice-models"
const worktreeGroup = Bun.argv[2] === "--worktree-group"
const voiceSession = Bun.argv[2] === "--voice-session"
const sessionRevert = Bun.argv[2] === "--session-revert"
const sessionForm = Bun.argv[2] === "--session-form"
const contextUsage = Bun.argv[2] === "--context-usage"
const permissionFlagUsage = Bun.argv[2] === "--permission-flag-usage"
const sessionStats = Bun.argv[2] === "--session-stats"
const sessionTitle = Bun.argv[2] === "--session-title"
const sessionMachineTools = Bun.argv[2] === "--session-machine-tools"
const generateMedia = Bun.argv[2] === "--generate-media"
const integrationGroup = Bun.argv[2] === "--integration-group"
const mcpGroup = Bun.argv[2] === "--mcp-group"
const automationGroup = Bun.argv[2] === "--automation-group"
const ptyGroup = Bun.argv[2] === "--pty-group"
const pluginGroup = Bun.argv[2] === "--plugin-group"
const machinePush = Bun.argv[2] === "--machine-push"
const miscGroups = Bun.argv[2] === "--misc-groups"
const sessionSnapshot = Bun.argv[2] === "--session-snapshot"
const generateExecute = Bun.argv[2] === "--generate-execute"
const ptyWs = Bun.argv[2] === "--pty-ws"
const persistentPty = Bun.argv[2] === "--persistent-pty"
const wsLinks = Bun.argv[2] === "--ws-links"
const mcpRuntime = Bun.argv[2] === "--mcp-runtime"
const mcpTools = Bun.argv[2] === "--mcp-tools"
const mcpRemote = Bun.argv[2] === "--mcp-remote"
const mcpModern = Bun.argv[2] === "--mcp-modern"
const mcpPool = Bun.argv[2] === "--mcp-pool"
const mcpExt = Bun.argv[2] === "--mcp-ext"
const clientMcp = Bun.argv[2] === "--client-mcp"
const catalogs = Bun.argv[2] === "--catalogs"
const catalogFull = Bun.argv[2] === "--catalog-full"
const catalogFlags = Bun.argv[2] === "--catalog-flags"
const catalogEnv = Bun.argv[2] === "--catalog-env"
;(globalThis as { __catalogEnvMode?: boolean }).__catalogEnvMode = catalogEnv
const catalogLocal = Bun.argv[2] === "--catalog-local"
const command = Bun.argv.slice(
  fsList || fsReadFind || fsWrite || shellGroup || generateText || configUpdate || projectUpdate || pushSession || spaceSubscribe || pairingMode || artifactsMode || ptySnapshot || artifactUpdated || pluginInventory || pluginUpdated || pluginPackage || pluginOps || pluginExec || pluginHooks || pluginCommand || pluginSessionHost || pluginSessionOps || pluginSessionGmc || pluginAgent || pluginModel || pluginProvider || pluginVcs || pluginSkill || pluginReference || pluginIntegration || pluginPermission || pluginRpc || pluginMcp || pluginWebsearch || pluginWorktree || pluginAisdk || pluginAisdkLanguage || pluginAisdkBuild || pluginArtifactDomain || pluginPush || pluginCredential || pluginAutomation || pluginTerminal || pluginGenerate || pluginNpmReify || pluginNpmDeps || pluginNpmGit || pluginNpmGitSemver || pluginNpmGitPath || pluginPushSend || pluginArtifactPublish || pluginNpm || ptyVt || ptyVtEdit || ptyAttach || ptyColor || machineLink || machineLinkHandshake || machineUpdateRpc || machineMux || machineFile || machineFileTicket || jobGroup || secretMigration || skillFileWatch || vcsInitMode || locationReload || websearchMode || blobGroup || credentialGroup || debugGroup || worktreeList || worktreeGroup || mediaGet || voiceModels || voiceSession || sessionRevert || sessionForm || contextUsage || permissionFlagUsage || sessionStats || sessionTitle || sessionMachineTools || generateMedia || integrationGroup || mcpGroup || automationGroup || ptyGroup || pluginGroup || machinePush || miscGroups || sessionSnapshot || generateExecute || ptyWs || persistentPty || wsLinks || mcpRuntime || mcpTools || mcpRemote || mcpModern || mcpPool || mcpExt || clientMcp || vcsShells || vcsDiff || location || event || sessionActive || sessionAdmission || startup || sessionInterrupt || catalogs || catalogFull || catalogFlags || catalogEnv || catalogLocal || sessionTools || sessionEvents || sessionShell || sessionShellBackground || sessionSubagent || sessionWrite || sessionAttach || sessionEdit || sessionGlob || sessionGrep || sessionAttachMedia || sessionPatch || sessionSkill || sessionPermission || permissionInteractive || sessionAttachSkills || sessionAttachAv || sessionMessages || sessionInboxOps || sessionMessageGet || sessionSynthetic || sessionShellUser || sessionSkillActivate || sessionCommand || sessionContext || sessionBackground || sessionGenerate || sessionSwitch || sessionRemove || sessionMove || sessionCompact || sessionList || sessionFork || sessionDiff || sessionLog || sessionViewEnv || sessionTransfer || sessionInstructions ? 3 : 2,
)
const [program = process.execPath, ...args] = command.length
  ? command
  : [process.execPath, "--preload", Bun.resolveSync("@opentui/solid/preload", cli), path.join(cli, "src/index.ts")]
const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-stdio-")))
if (location || sessionActive || sessionAdmission || startup || sessionInterrupt || catalogs || catalogFull || catalogFlags || catalogEnv || catalogLocal || sessionTools || sessionEvents || sessionShell || sessionShellBackground || sessionSubagent || sessionWrite || sessionAttach || sessionEdit || sessionGlob || sessionGrep || sessionAttachMedia || sessionPatch || sessionSkill || sessionPermission || permissionInteractive || sessionAttachSkills || sessionAttachAv || sessionMessages || sessionInboxOps || sessionMessageGet || sessionSynthetic || sessionShellUser || sessionSkillActivate || sessionCommand || sessionContext || sessionBackground || sessionGenerate || sessionSwitch || sessionRemove || sessionMove || sessionCompact || sessionList || sessionFork || sessionDiff || sessionLog || sessionViewEnv || sessionTransfer || sessionInstructions || skillFileWatch || vcsInitMode || locationReload || websearchMode || blobGroup || credentialGroup || debugGroup || worktreeList || worktreeGroup || mediaGet || voiceModels || voiceSession || sessionRevert || sessionForm || contextUsage || permissionFlagUsage || sessionStats || sessionTitle || sessionMachineTools || generateMedia || integrationGroup || mcpGroup || automationGroup || ptyGroup || pluginGroup || machinePush || miscGroups || sessionSnapshot || generateExecute || ptyWs || persistentPty || wsLinks || mcpRuntime || mcpTools || mcpRemote || mcpModern || mcpPool || mcpExt || clientMcp || configUpdate || projectUpdate || pushSession || spaceSubscribe || pairingMode || artifactsMode || ptySnapshot || artifactUpdated || pluginInventory || pluginUpdated || pluginPackage || pluginOps || pluginExec || pluginHooks || pluginCommand || pluginSessionHost || pluginSessionOps || pluginSessionGmc || pluginAgent || pluginModel || pluginProvider || pluginVcs || pluginSkill || pluginReference || pluginIntegration || pluginPermission || pluginRpc || pluginMcp || pluginWebsearch || pluginWorktree || pluginAisdk || pluginAisdkLanguage || pluginAisdkBuild || pluginArtifactDomain || pluginPush || pluginCredential || pluginAutomation || pluginTerminal || pluginGenerate || pluginNpmReify || pluginNpmDeps || pluginNpmGit || pluginNpmGitSemver || pluginNpmGitPath || pluginPushSend || pluginArtifactPublish || pluginNpm || ptyVt || ptyVtEdit || ptyAttach || ptyColor || machineLink || machineUpdateRpc || machineMux || machineFile || machineFileTicket || machineLinkHandshake) {
  // Location boot can cache identity in VCS metadata. Never let a fixture resolve a real checkout.
  for (let directory = root; ; directory = path.dirname(directory)) {
    if ([".git", ".hg"].some((marker) => existsSync(path.join(directory, marker)))) {
      await rm(root, { recursive: true, force: true })
      throw new Error("Run this probe with TMPDIR outside any Git or Mercurial checkout")
    }
    if (path.dirname(directory) === directory) break
  }
}
let npmRegistryUrl: string | undefined
let npmRegistryServer: { stop: (closeActive?: boolean) => Promise<unknown> } | undefined
const workspace = pluginNpmGitPath ? await prepareNpmGitPathRepo(root) : pluginNpmGitSemver ? await prepareNpmGitSemverRepo(root) : pluginNpmGit ? await prepareNpmGitRepo(root) : pluginNpmDeps ? await prepareNpmDepsRegistry(root) : pluginNpmReify ? await prepareNpmRegistry(root) : pluginNpm ? await prepareNpmCache(root) : fsList ? await prepareListing(root) : fsReadFind ? await prepareReadFind(root) : vcsShells || vcsDiff || worktreeGroup || sessionSnapshot || pluginVcs || pluginWorktree ? await prepareVcsRepo(root) : root
const localEnv = { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, HOME: root, USERPROFILE: root }
const gitEnv = {
  ...localEnv,
  GIT_CONFIG_GLOBAL: devNull,
  GIT_CONFIG_NOSYSTEM: "1",
  GIT_TERMINAL_PROMPT: "0",
  GIT_ALLOW_PROTOCOL: "file",
}
const password = "standalone-contract-fixture"
const session = pluginArtifactPublish ? pluginCommandModel() : pluginPushSend ? pluginCommandModel() : pluginNpmGitPath ? pluginCommandModel() : pluginNpmGitSemver ? pluginCommandModel() : pluginNpmGit ? pluginCommandModel() : pluginNpmDeps ? pluginCommandModel() : pluginNpmReify ? pluginCommandModel() : pluginGenerate ? pluginCommandModel() : pluginTerminal ? pluginCommandModel() : pluginAutomation ? pluginCommandModel() : pluginCredential ? pluginCommandModel() : pluginPush ? pluginCommandModel() : pluginArtifactDomain ? pluginCommandModel() : pluginAisdkBuild ? aisdkBuildModel() : pluginAisdkLanguage ? pluginCommandModel() : pluginAisdk ? pluginCommandModel() : pluginWorktree ? pluginCommandModel() : pluginWebsearch ? pluginCommandModel() : pluginNpm ? pluginCommandModel() : pluginMcp ? pluginCommandModel() : pluginRpc ? pluginCommandModel() : pluginPermission ? pluginPermissionModel() : pluginIntegration ? pluginCommandModel() : pluginReference ? pluginCommandModel() : pluginSkill ? pluginCommandModel() : pluginVcs ? pluginCommandModel() : pluginProvider ? pluginCommandModel() : pluginModel ? pluginCommandModel() : pluginAgent ? pluginCommandModel() : pluginSessionGmc ? pluginCommandModel() : pluginSessionOps ? pluginCommandModel() : pluginSessionHost ? pluginCommandModel() : pluginCommand ? pluginCommandModel() : pluginHooks ? pluginHooksModel() : pluginExec ? pluginExecModel() : sessionMachineTools ? machineToolsModel() : sessionTitle ? titleModel() : sessionActive || sessionInterrupt ? gatedModel() : sessionSubagent ? subagentModel() : sessionShellBackground ? shellBackgroundModel() : sessionShell ? shellModel() : sessionSnapshot ? snapshotModel() : generateExecute ? imageGenModel() : clientMcp ? clientMcpModel() : mcpTools ? mcpCallModel() : ptyWs || persistentPty || wsLinks || mcpRuntime || mcpRemote || mcpModern || mcpPool || mcpExt ? gatedModel() : sessionWrite ? writeModel() : sessionAttach ? gatedModel() : sessionEdit ? editModel() : sessionGlob ? globModel() : sessionGrep ? grepModel() : sessionAttachMedia ? mediaModel() : sessionPatch ? patchModel() : sessionSkill ? skillModel() : permissionInteractive ? interactivePermissionModel() : sessionPermission ? permissionModel() : sessionCommand ? commandModel() : sessionAttachSkills || sessionAttachAv ? gatedModel() : sessionTools || sessionEvents || sessionMessages || sessionInboxOps || sessionMessageGet || sessionSynthetic || sessionShellUser || sessionSkillActivate || sessionCommand || sessionContext || sessionBackground ? toolsModel() : sessionGenerate || sessionSwitch || sessionRemove || sessionMove || sessionCompact || sessionList || sessionFork || sessionDiff || sessionLog || sessionViewEnv || sessionTransfer || sessionInstructions || generateText || configUpdate || projectUpdate || pushSession || spaceSubscribe || pairingMode || artifactsMode || ptySnapshot || artifactUpdated || pluginInventory || pluginUpdated || pluginOps || ptyVt || ptyVtEdit || ptyAttach || ptyColor || machineLink || jobGroup || secretMigration || skillFileWatch || vcsInitMode || locationReload || websearchMode || blobGroup || credentialGroup || debugGroup || worktreeList || worktreeGroup || mediaGet || voiceModels || voiceSession || sessionRevert || sessionForm || contextUsage || permissionFlagUsage || sessionStats || sessionTitle || sessionMachineTools || generateMedia || integrationGroup || mcpGroup || automationGroup || ptyGroup || pluginGroup || machinePush || miscGroups || sessionSnapshot || generateExecute || ptyWs || persistentPty || wsLinks || mcpRuntime || mcpTools || mcpRemote || mcpModern || mcpPool || mcpExt ? gatedModel() : undefined
const admissionTimes = new Map<string, number>()
try {
  if (sessionAdmission) {
    await run("enqueue")
    await run("reopen")
  } else {
    await run()
  }
} finally {
  await npmRegistryServer?.stop(true).catch(() => {})
  await session?.close()
  await rm(root, { recursive: true, force: true })
}

async function run(admissionPhase?: "enqueue" | "reopen") {
  const child = spawn(program, [...args, "serve", "--stdio", "--port", "0"], {
    cwd: workspace,
    env: {
      ...(location || sessionAdmission || startup || sessionInterrupt || catalogs || catalogFull || catalogFlags || catalogEnv || catalogLocal ? gitEnv : localEnv),
      TMPDIR: root,
      TMP: root,
      TEMP: root,
      XDG_CACHE_HOME: path.join(root, "cache"),
      XDG_CONFIG_HOME: path.join(root, "config"),
      XDG_DATA_HOME: path.join(root, "data"),
      XDG_STATE_HOME: path.join(root, "state"),
      OPENCODE_PASSWORD: password,
      OPENCODE_CONFIG_CONTENT: JSON.stringify(
        session?.config ?? (startup ? startupContent() : catalogs ? catalogContent(root) : pluginPackage ? { plugins: ["fixture-pkg@1.0.0", "./local-missing-pkg"] } : pluginNpm ? { plugins: ["fixture-pkg@1.0.0"] } : {}),
      ),
      OPENCODE_DISABLE_PROJECT_CONFIG: startup || catalogs || pluginInventory || pluginPackage || pluginOps || pluginExec || pluginHooks || pluginCommand || pluginSessionHost || pluginSessionOps || pluginSessionGmc || pluginAgent || pluginModel || pluginProvider || pluginVcs || pluginSkill || pluginReference || pluginIntegration || pluginPermission || pluginRpc || pluginMcp || pluginWebsearch || pluginWorktree || pluginAisdk || pluginAisdkLanguage || pluginAisdkBuild || pluginArtifactDomain || pluginPush || pluginCredential || pluginAutomation || pluginTerminal || pluginGenerate || pluginNpmReify || pluginNpmDeps || pluginNpmGit || pluginNpmGitSemver || pluginNpmGitPath || pluginPushSend || pluginArtifactPublish || pluginNpm || integrationGroup ? "0" : "1",
      OPENCODE_DISABLE_CLAUDE_CODE: catalogs ? "0" : "1",
      OPENCODE_DISABLE_MODELS_FETCH: "1",
      OPENCODE_DISABLE_FILEWATCHER: "1",
      OPENCODE_DISABLE_FFF: "1",
      OPENCODE_DB: admissionPhase ? path.join(root, "session-admission.sqlite") : ":memory:",
      ...(catalogFlags ? { OPENCODE_FLAGS: "model_speeds,model_promotions" } : secretMigration ? { OPENCODE_FLAGS: "env_secrets" } : {}),
      ...(pluginNpmDeps && npmRegistryUrl ? { npm_config_registry: npmRegistryUrl, NPM_CONFIG_REGISTRY: npmRegistryUrl } : {}),
      ...(pluginPushSend ? { NODE_EXTRA_CA_CERTS: path.join(root, "push-tls", "cert.pem"), SSL_CERT_FILE: path.join(root, "push-tls", "cert.pem") } : {}),
      ...(pluginArtifactPublish ? { OPENCODE_FLAGS: "artifacts" } : {}),
      ...(pluginNpmReify && npmRegistryUrl ? { npm_config_registry: npmRegistryUrl, NPM_CONFIG_REGISTRY: npmRegistryUrl } : {}),
      ...(catalogEnv ? { ANTHROPIC_API_KEY: "fixture-anthropic-key" } : {}),
      // Optional warm npm cache for probes whose TS side must download
      // packages (aisdk specs not vendored in the repo store). Unset by
      // default: the sandbox stays fully isolated.
      ...(process.env.OPENCODE_PROBE_NPM_CACHE ? { npm_config_cache: process.env.OPENCODE_PROBE_NPM_CACHE } : {}),
    },
    stdio: ["pipe", "pipe", "pipe"],
  })
  const exited = new Promise<void>((resolve) => child.once("close", resolve))
  const keepAlive = new Agent({ keepAlive: true })
  const output = createInterface({ input: child.stdout })
  const lines: string[] = []
  output.on("line", (line) => lines.push(line))
  let stderr = ""
  child.stderr.setEncoding("utf8").on("data", (chunk) => {
    stderr += chunk
  })
  child.on("error", (error) => {
    stderr += error.message
  })

  try {
    const [line] = await Promise.race([
      once(output, "line", { signal: AbortSignal.timeout(60_000) }),
      exited.then(() => {
        throw new Error("Server exited before printing its ready line")
      }),
    ])
    const ready = JSON.parse(line)
    assert.deepEqual(Object.keys(ready), ["url"])
    assert.match(ready.url, /^http:\/\/127\.0\.0\.1:[1-9]\d*$/)
    const url = new URL("/api/info", ready.url)
    const refused = await Promise.all([
      info(url),
      info(url, "opencode:incorrect-fixture-password"),
      info(url, `other:${password}`),
    ])
    const anonymous = refused[0]
    assert.ok(anonymous)
    for (const reply of refused) {
      assert.equal(reply.status, 401)
      assert.equal(reply.challenge, 'Basic realm="Secure Area"')
      assert.deepEqual(JSON.parse(reply.body), { _tag: "UnauthorizedError", message: "Authentication required" })
    }
    const accepted = await info(url, `opencode:${password}`)
    assert.equal(accepted.status, 200)
    assert.equal(accepted.challenge, undefined)
    const body = JSON.parse(accepted.body)
    assert.equal(typeof body.version, "string")
    assert.equal(body.pid, child.pid)
    assert.equal(body.hostname, hostname() || undefined)
    assert.deepEqual(body.urls, [ready.url])
    assert.deepEqual(body.paths, { tmp: path.join(root, "opencode") })
    assert.equal(typeof body.capabilities.persistentPty, "boolean")

    if (admissionPhase === "enqueue") {
      const rows = await recordAdmission(url.origin, root, password, admissionPhase)
      const stopped = once(child, "close", { signal: AbortSignal.timeout(5_000) })
      // Kill after the admission response, without giving shutdown a chance to flush the inbox.
      assert.ok(child.kill("SIGKILL"))
      assert.deepEqual(await stopped, [null, "SIGKILL"])
      assert.deepEqual(lines, [line])
      console.log(serializeRows(rows))
      return
    }

    const events = event ? await recordEvents(url.origin, password) : undefined
    const records = admissionPhase
      ? await recordAdmission(url.origin, root, password, admissionPhase)
      : fsList
        ? await recordListing(url.origin, root, workspace, password)
        : shellGroup
          ? await recordShellGroup(url.origin, root, password)
          : fsWrite
          ? await recordFsWrite(url.origin, root, password)
          : fsReadFind
          ? await recordReadFind(url.origin, root, password)
          : vcsDiff
            ? await recordVcsDiff(url.origin, root, workspace, password)
            : vcsShells
            ? await recordVcsShells(url.origin, root, workspace, password)
        : location
          ? await recordLocation(url.origin, root, password, gitEnv)
          : sessionInterrupt
            ? await recordSessionInterrupt(url.origin, root, password, session!)
            : catalogs
              ? await recordCatalogs(url.origin, root, password)
              : catalogFull || catalogFlags || catalogEnv
                ? await recordCatalogFull(url.origin, root, password)
              : catalogLocal
                ? await recordCatalogLocal(url.origin, root, password)
              : session
                ? sessionAttachAv
                  ? await recordSessionAttachAv(url.origin, root, password, session)
                  : sessionAttachSkills
                  ? await recordSessionAttachSkills(url.origin, root, password, session)
                  : sessionPermission
                  ? await recordSessionPermission(url.origin, root, password, session)
                  : sessionSkill
                  ? await recordSessionSkill(url.origin, root, password, session)
                  : sessionPatch
                  ? await recordSessionPatch(url.origin, root, password, session)
                  : sessionAttachMedia
                  ? await recordSessionAttachMedia(url.origin, root, password, session)
                  : sessionGrep
                  ? await recordSessionGrep(url.origin, root, password, session)
                  : sessionGlob
                  ? await recordSessionGlob(url.origin, root, password, session)
                  : sessionEdit
                  ? await recordSessionEdit(url.origin, root, password, session)
                  : sessionAttach
                  ? await recordSessionAttach(url.origin, root, password, session)
                  : sessionWrite
                  ? await recordSessionWrite(url.origin, root, password, session)
                  : sessionSubagent
                  ? await recordSessionSubagent(url.origin, root, password, session)
                  : sessionShellBackground
                  ? await recordSessionShellBackground(url.origin, root, password, session)
                  : sessionShell
                  ? await recordSessionShell(url.origin, root, password, session)
                  : sessionEvents
                  ? await recordSessionEvents(url.origin, root, password, session)
                  : mcpTools
                  ? await recordMcpTools(url.origin, root, password, session)
                  : mcpRemote
                  ? await recordMcpRemote(url.origin, root, password)
                  : mcpModern
                  ? await recordMcpModern(url.origin, root, password)
                  : mcpPool
                  ? await recordMcpPool(url.origin, root, password)
                  : mcpExt
                  ? await recordMcpExt(url.origin, root, password)
                  : clientMcp
                  ? await recordClientMcp(url.origin, root, password, session!)
                  : mcpRuntime
                  ? await recordMcpRuntime(url.origin, root, password, session)
                  : wsLinks
                  ? await recordWsLinks(url.origin, root, password)
                  : persistentPty
                  ? await recordPersistentPty(url.origin, root, password, session)
                  : ptyWs
                  ? await recordPtyWs(url.origin, root, password)
                  : generateExecute
                  ? await recordGenerateExecute(url.origin, root, password, session)
                  : sessionSnapshot
                  ? await recordSessionSnapshot(url.origin, root, password, session)
                  : miscGroups
                  ? await recordMiscGroups(url.origin, root, password)
                  : machineLink
                  ? await recordMachineLink(url.origin, root, password)
                  : ptyColor
                  ? await recordPtyColor(url.origin, root, password)
                  : ptyAttach
                  ? await recordPtyAttach(url.origin, root, password)
                  : ptyVtEdit
                  ? await recordPtyVtEdit(url.origin, root, password)
                  : ptyVt
                  ? await recordPtyVt(url.origin, root, password)
                  : pluginUpdated
                  ? await recordPluginUpdated(url.origin, root, password)
                  : pluginOps
                  ? await recordPluginOps(url.origin, root, password)
                  : pluginArtifactPublish
                  ? await recordPluginArtifactPublish(url.origin, root, password, session)
                  : pluginPushSend
                  ? await recordPluginPushSend(url.origin, root, password, session)
                  : pluginNpmGitPath
                  ? await recordPluginNpmGit(url.origin, root, password, session)
                  : pluginNpmGitSemver
                  ? await recordPluginNpmGit(url.origin, root, password, session)
                  : pluginNpmGit
                  ? await recordPluginNpmGit(url.origin, root, password, session)
                  : pluginNpmDeps
                  ? await recordPluginNpmDeps(url.origin, root, password, session)
                  : pluginNpmReify
                  ? await recordPluginNpm(url.origin, root, password, session)
                  : pluginNpm
                  ? await recordPluginNpm(url.origin, root, password, session)
                  : pluginGenerate
                  ? await recordPluginGenerate(url.origin, root, password, session)
                  : pluginTerminal
                  ? await recordPluginTerminal(url.origin, root, password, session)
                  : pluginAutomation
                  ? await recordPluginAutomation(url.origin, root, password, session)
                  : pluginCredential
                  ? await recordPluginCredential(url.origin, root, password, session)
                  : pluginPush
                  ? await recordPluginPush(url.origin, root, password, session)
                  : pluginArtifactDomain
                  ? await recordPluginArtifactDomain(url.origin, root, password, session)
                  : pluginAisdkBuild
                  ? await recordPluginAisdkBuild(url.origin, root, password, session, root)
                  : pluginAisdkLanguage
                  ? await recordPluginAisdkLanguage(url.origin, root, password, session)
                  : pluginAisdk
                  ? await recordPluginAisdk(url.origin, root, password, session)
                  : pluginWorktree
                  ? await recordPluginWorktree(url.origin, root, password, session)
                  : pluginWebsearch
                  ? await recordPluginWebsearch(url.origin, root, password, session)
                  : pluginMcp
                  ? await recordPluginMcp(url.origin, root, password, session)
                  : pluginRpc
                  ? await recordPluginRpc(url.origin, root, password, session)
                  : pluginPermission
                  ? await recordPluginPermission(url.origin, root, password, session)
                  : pluginIntegration
                  ? await recordPluginIntegration(url.origin, root, password, session)
                  : pluginReference
                  ? await recordPluginReference(url.origin, root, password, session)
                  : pluginSkill
                  ? await recordPluginSkill(url.origin, root, password, session)
                  : pluginVcs
                  ? await recordPluginVcs(url.origin, root, password, session)
                  : pluginProvider
                  ? await recordPluginProvider(url.origin, root, password, session)
                  : pluginModel
                  ? await recordPluginModel(url.origin, root, password, session)
                  : pluginAgent
                  ? await recordPluginAgent(url.origin, root, password, session)
                  : pluginSessionGmc
                  ? await recordPluginSessionGmc(url.origin, root, password, session)
                  : pluginSessionOps
                  ? await recordPluginSessionOps(url.origin, root, password, session)
                  : pluginSessionHost
                  ? await recordPluginSessionHost(url.origin, root, password, session)
                  : pluginCommand
                  ? await recordPluginCommand(url.origin, root, password, session)
                  : pluginHooks
                  ? await recordPluginHooks(url.origin, root, password, session)
                  : pluginExec
                  ? await recordPluginExec(url.origin, root, password, session)
                  : pluginInventory
                  ? await recordPluginInventory(url.origin, root, password)
                  : artifactUpdated
                  ? await recordArtifactUpdated(url.origin, root, password)
                  : ptySnapshot
                  ? await recordPtySnapshot(url.origin, root, password)
                  : artifactsMode
                  ? await recordArtifacts(url.origin, root, password)
                  : pairingMode
                  ? await recordPairing(url.origin, root, password)
                  : spaceSubscribe
                  ? await recordSpaceSubscribe(url.origin, root, password)
                  : machinePush
                  ? await recordMachinePush(url.origin, root, password)
                  : pushSession
                  ? await recordPushSession(url.origin, root, password)
                  : pluginGroup
                  ? await recordPluginGroup(url.origin, root, password)
                  : ptyGroup
                  ? await recordPtyGroup(url.origin, root, password)
                  : automationGroup
                  ? await recordAutomationGroup(url.origin, root, password, session)
                  : mcpGroup
                  ? await recordMcpGroup(url.origin, root, password, session)
                  : integrationGroup
                  ? await recordIntegrationGroup(url.origin, root, password, session)
                  : generateMedia
                  ? await recordGenerateMedia(url.origin, root, password, session)
                  : sessionMachineTools
                  ? await recordSessionMachineTools(url.origin, root, password, session)
                  : sessionTitle
                  ? await recordSessionTitle(url.origin, root, password, session)
                  : sessionStats
                  ? await recordSessionStats(url.origin, root, password, session)
                  : permissionFlagUsage
                  ? await recordPermissionFlagUsage(url.origin, root, password, session)
                  : contextUsage
                  ? await recordContextUsage(url.origin, root, password, session)
                  : sessionForm
                  ? await recordSessionForm(url.origin, root, password, session)
                  : sessionRevert
                  ? await recordSessionRevert(url.origin, root, password, session)
                  : voiceSession
                  ? await recordVoiceSession(url.origin, root, password)
                  : worktreeGroup
                  ? await recordWorktreeGroup(url.origin, root, workspace, password, session)
                  : voiceModels
                  ? await recordVoiceModels(url.origin, root, password)
                  : mediaGet
                  ? await recordMediaGet(url.origin, root, password, session)
                  : worktreeList
                  ? await recordWorktreeList(url.origin, root, password, session)
                  : debugGroup
                  ? await recordDebugGroup(url.origin, root, password, session)
                  : credentialGroup
                  ? await recordCredentialGroup(url.origin, root, password)
                  : blobGroup
                  ? await recordBlobGroup(url.origin, root, password, session)
                  : websearchMode
                  ? await recordWebsearch(url.origin, root, password)
                  : locationReload
                  ? await recordLocationReload(url.origin, root, password)
                  : vcsInitMode
                  ? await recordVcsInit(url.origin, root, password)
                  : skillFileWatch
                  ? await recordSkillFileWatch(url.origin, root, password)
                  : secretMigration
                  ? await recordSecretMigration(url.origin, root, password)
                  : jobGroup
                  ? await recordJobGroup(url.origin, root, password, session)
                  : configUpdate
                  ? await recordConfigUpdate(url.origin, root, password)
                  : projectUpdate
                  ? await recordProjectUpdate(url.origin, root, password)
                  : generateText
                  ? await recordGenerateText(url.origin, root, password, session)
                  : sessionInstructions
                  ? await recordSessionInstructions(url.origin, root, password, session)
                  : sessionTransfer
                  ? await recordSessionTransfer(url.origin, root, password, session)
                  : sessionViewEnv
                  ? await recordSessionViewEnv(url.origin, root, password, session)
                  : sessionLog
                  ? await recordSessionLog(url.origin, root, password, session)
                  : sessionDiff
                  ? await recordSessionDiff(url.origin, root, password, session)
                  : sessionFork
                  ? await recordSessionFork(url.origin, root, password, session)
                  : sessionList
                  ? await recordSessionList(url.origin, root, password, session)
                  : sessionCompact
                  ? await recordSessionCompact(url.origin, root, password, session)
                  : sessionMove
                  ? await recordSessionMove(url.origin, root, password, session)
                  : sessionRemove
                  ? await recordSessionRemove(url.origin, root, password, session)
                  : sessionSwitch
                  ? await recordSessionSwitch(url.origin, root, password, session)
                  : sessionGenerate
                  ? await recordSessionGenerate(url.origin, root, password, session)
                  : sessionBackground
                  ? await recordSessionBackground(url.origin, root, password, session)
                  : sessionContext
                  ? await recordSessionContext(url.origin, root, password, session)
                  : sessionCommand
                  ? await recordSessionCommand(url.origin, root, password, session)
                  : sessionSkillActivate
                  ? await recordSessionSkillActivate(url.origin, root, password, session)
                  : sessionShellUser
                  ? await recordSessionShellUser(url.origin, root, password, session)
                  : sessionSynthetic
                  ? await recordSessionSynthetic(url.origin, root, password, session)
                  : sessionMessageGet
                  ? await recordSessionMessageGet(url.origin, root, password, session)
                  : permissionInteractive
                  ? await recordPermissionInteractive(url.origin, root, password, session)
                  : sessionInboxOps
                  ? await recordSessionInboxOps(url.origin, root, password, session)
                  : sessionMessages
                  ? await recordSessionMessages(url.origin, root, password, session)
                  : sessionTools
                  ? await recordSessionTools(url.origin, root, password, session)
                  : sessionInterrupt
                    ? await recordSessionInterrupt(url.origin, root, password, session)
                    : await recordSessionActive(url.origin, root, password, session)
                : startup
                  ? await recordStartup(url.origin, root, password, gitEnv)
                  : pluginPackage
                    ? await recordPluginPackage(url.origin, root, password)
                    : machineLinkHandshake
                      ? await recordMachineLinkHandshake(url.origin, root, password)
                      : machineUpdateRpc
                        ? await recordMachineUpdateRpc(url.origin, root, password)
                        : machineMux
                          ? await recordMachineMux(url.origin, root, password)
                          : machineFileTicket
                            ? await recordMachineFileTicket(url.origin, root, password)
                          : machineFile
                            ? await recordMachineFile(url.origin, root, password)
                            : undefined
    // Keep the EOF check independent of the server's idle timeout during a longer replay.
    const freed = once(keepAlive, "free", { signal: AbortSignal.timeout(5_000) })
    const [idleReply, [idle]] = await Promise.all([info(url, `opencode:${password}`, keepAlive), freed])
    assert.equal(idleReply.status, 200)
    assert.equal(idle.destroyed, false)
    const eventSocket = events?.response.socket
    if (events) {
      assert.ok(
        eventSocket && !eventSocket.destroyed && !events.response.complete,
        "event stream must be open before EOF",
      )
    }
    const deadline = AbortSignal.timeout(5_000)
    const idleClosed = once(idle, "close", { signal: deadline })
    const eventClosed = eventSocket && once(eventSocket, "close", { signal: deadline })
    const afterEof = once(child, "close", { signal: deadline })
    child.stdin.end()
    const [status] = await Promise.all([afterEof, idleClosed, eventClosed])
    assert.deepEqual(status, [0, null])
    assert.deepEqual(lines, [line])
    await assert.rejects(info(url, `opencode:${password}`), { code: "ECONNREFUSED" })
    const rows = events
      ? [
          ...events.records,
          { name: "stdin EOF with stream open", exit: status[0], streamClosed: eventSocket?.destroyed },
        ]
      : records
    console.log(
      rows
        ? serializeRows(rows)
        : JSON.stringify({
            ready: "one JSON URL on loopback with an ephemeral port",
            rejected: { ...anonymous, body: JSON.parse(anonymous.body) },
            accepted: {
              status: accepted.status,
              version: body.version,
              pid: "matches process",
              hostname: "matches OS",
              urls: "matches ready URL",
              tmp: "matches isolated temp directory",
              capabilities: body.capabilities,
            },
            eof: { exit: 0, listening: false },
          }),
    )
  } catch (error) {
    if (stderr) process.stderr.write(stderr)
    throw error
  } finally {
    keepAlive.destroy()
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL")
    await exited
  }
}

function serializeRows(rows: readonly unknown[]) {
  return rows
    .map((result) =>
      JSON.stringify(result, (_, value) => (typeof value === "string" ? value.replaceAll(root, "$ROOT") : value)),
    )
    .join("\n")
}

async function prepareListing(root: string) {
  const workspace = path.join(root, "working directory")
  const sibling = path.join(root, "other")
  await Promise.all([mkdir(path.join(workspace, "Z-folder"), { recursive: true }), mkdir(sibling)])
  await Promise.all([
    ...["Z.txt", "a+b.txt", "é.txt", ".hidden", "Z-folder/nested.txt"].map((file) =>
      writeFile(path.join(workspace, file), "fixture\n"),
    ),
    writeFile(path.join(sibling, "sibling.txt"), "fixture\n"),
    symlink("Z-folder", path.join(workspace, "linked"), "dir"),
  ])
  return workspace
}

async function prepareReadFind(root: string) {
  const workspace = path.join(root, "readfind")
  await mkdir(path.join(workspace, "src"), { recursive: true })
  await Promise.all([
    writeFile(path.join(workspace, "hello.txt"), "Hello, fixture world!\n"),
    writeFile(path.join(workspace, "src", "main.ts"), "export const main = 1\n"),
    writeFile(path.join(workspace, "src", "util.ts"), "export const util = 2\n"),
    writeFile(path.join(workspace, "README.md"), "# Fixture\n"),
  ])
  return workspace
}

async function recordReadFind(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const get = async (route: string, headers: Record<string, string> = {}) => {
    const response = await fetch(new URL(route, origin), {
      headers: { authorization: `Basic ${btoa(`opencode:${password}`)}`, ...headers },
    })
    return { status: response.status, headers: response.headers, body: await response.text() }
  }

  const full = await get("/api/fs/read/hello.txt")
  assert.equal(full.status, 200, `read full: ${full.status} ${full.body}`)
  assert.equal(full.body, "Hello, fixture world!\n")
  const etag = full.headers.get("etag") ?? ""
  assert.ok(etag.startsWith('W/"'), `etag: ${etag}`)
  records.push({ name: "read full", status: full.status, body: { text: full.body, hasEtag: Boolean(etag), contentType: full.headers.get("content-type") } })

  const ranged = await get("/api/fs/read/hello.txt", { range: "bytes=7-13" })
  assert.equal(ranged.status, 206, `read range: ${ranged.status} ${ranged.body}`)
  assert.equal(ranged.body, "fixture")
  records.push({ name: "read range", status: ranged.status, body: { text: ranged.body, contentRange: ranged.headers.get("content-range") } })

  const suffix = await get("/api/fs/read/hello.txt", { range: "bytes=-6" })
  assert.equal(suffix.status, 206, `read suffix: ${suffix.status} ${suffix.body}`)
  records.push({ name: "read suffix range", status: suffix.status, body: { text: suffix.body } })

  const unsatisfiable = await get("/api/fs/read/hello.txt", { range: "bytes=9999-10000" })
  assert.equal(unsatisfiable.status, 416, `read unsatisfiable: ${unsatisfiable.status}`)
  records.push({ name: "read unsatisfiable", status: unsatisfiable.status, body: { contentRange: unsatisfiable.headers.get("content-range") } })

  const revalidated = await get("/api/fs/read/hello.txt", { "if-none-match": etag })
  assert.equal(revalidated.status, 304, `read revalidate: ${revalidated.status}`)
  records.push({ name: "read not modified", status: revalidated.status, body: { empty: revalidated.body === "" } })

  const missing = await get("/api/fs/read/nope.txt")
  assert.equal(missing.status, 404, `read missing: ${missing.status} ${missing.body}`)
  records.push({ name: "read missing", status: missing.status, body: JSON.parse(missing.body) })

  const escape = await get("/api/fs/read/%2Fetc%2Fpasswd")
  assert.equal(escape.status, 404, `read escape: ${escape.status} ${escape.body}`)
  records.push({ name: "read escape confined", status: escape.status, body: JSON.parse(escape.body) })

  const found = await get("/api/fs/find?query=main&type=file")
  assert.equal(found.status, 200, `find: ${found.status} ${found.body}`)
  const foundBody = JSON.parse(found.body) as { data: { path: string; type: string }[] }
  const paths = foundBody.data.map((e) => e.path)
  assert.ok(paths.includes("src/main.ts"), `find paths: ${paths.join(",")}`)
  records.push({ name: "find main file", status: found.status, body: { paths } })

  const foundAll = await get("/api/fs/find?query=src")
  assert.equal(foundAll.status, 200, `find all: ${foundAll.status} ${foundAll.body}`)
  const allBody = JSON.parse(foundAll.body) as { data: { path: string; type: string }[] }
  records.push({ name: "find src mixed", status: foundAll.status, body: { paths: allBody.data.map((e) => e.path) } })
  return records
}

async function gitFixture(cwd: string, args: string[]) {
  const { spawnSync } = await import("node:child_process")
  const result = spawnSync("git", args, { cwd, env: { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_SYSTEM: "/dev/null" }, encoding: "utf8" })
  assert.equal(result.status, 0, `git ${args.join(" ")}: ${result.stderr}`)
  return result.stdout
}

async function prepareNpmCache(root: string) {
  // Seed the npm cache in TS layout before the server boots, installing
  // the fixture package with the real npm CLI (offline: local source).
  const srcDir = path.join(root, "fixture-pkg-src")
  await mkdir(srcDir, { recursive: true })
  await writeFile(path.join(srcDir, "package.json"), JSON.stringify({ name: "fixture-pkg", version: "1.0.0", type: "module", exports: { ".": "./server.js" } }) + "\n")
  await writeFile(path.join(srcDir, "server.js"), "export default { id: \"fixture.npm-pkg\", async setup(ctx) { await ctx.command.transform((editor) => { editor.add({ name: \"npm-run\", description: \"Run via the installed npm package\", execute: async (input) => { await ctx.session.synthetic({ sessionID: input.sessionID, text: \"npm-ran\", delivery: \"steer\" }) } }) }) } }\n")
  const genRoot = path.join(root, "cache", "opencode", "npm", "fixture-pkg@1.0.0", "1700000000000")
  await mkdir(genRoot, { recursive: true })
  const install = Bun.spawnSync(["npm", "install", "--prefix", genRoot, "--ignore-scripts", "--no-audit", "--no-fund", srcDir], { env: { ...process.env, HOME: root } })
  assert.equal(install.exitCode, 0, `npm install failed: ${install.stderr?.toString()}`)
  await writeFile(path.join(root, "opencode.json"), JSON.stringify({ plugins: ["fixture-pkg@1.0.0"] }) + "\n")
  return root
}

async function prepareNpmRegistry(root: string) {
  // Local registry fixture: packument + tarball for a tiny plugin
  // package, served over HTTP. Nothing is seeded into the npm cache;
  // both servers must reify the spec themselves.
  const srcDir = path.join(root, "registry-pkg-src", "package")
  await mkdir(srcDir, { recursive: true })
  await writeFile(
    path.join(srcDir, "package.json"),
    JSON.stringify({ name: "fixture-reg-pkg", version: "1.2.3", type: "module", exports: { ".": "./server.js" } }) + "\n",
  )
  await writeFile(
    path.join(srcDir, "server.js"),
    "export default { id: \"fixture.reg-pkg\", async setup(ctx) { await ctx.command.transform((editor) => { editor.add({ name: \"npm-run\", description: \"Run via the reified registry package\", execute: async (input) => { await ctx.session.synthetic({ sessionID: input.sessionID, text: \"npm-ran\", delivery: \"steer\" }) } }) }) } }\n",
  )
  const packed = Bun.spawnSync(["tar", "-czf", "-", "-C", path.join(root, "registry-pkg-src"), "package"], { env: { ...process.env, HOME: root } })
  assert.equal(packed.exitCode, 0, `tar failed: ${packed.stderr?.toString()}`)
  const tarball = Buffer.from(packed.stdout)
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/fixture-reg-pkg": {
        GET: (request) => {
          const base = new URL(request.url).origin
          return Response.json({
            name: "fixture-reg-pkg",
            "dist-tags": { latest: "1.2.3" },
            versions: {
              "1.2.3": {
                name: "fixture-reg-pkg",
                version: "1.2.3",
                dist: { tarball: `${base}/fixture-reg-pkg/-/fixture-reg-pkg-1.2.3.tgz` },
              },
            },
          })
        },
      },
      "/fixture-reg-pkg/-/fixture-reg-pkg-1.2.3.tgz": {
        GET: () => new Response(tarball, { headers: { "content-type": "application/octet-stream" } }),
      },
    },
  })
  npmRegistryServer = server
  npmRegistryUrl = server.url.href.replace(/\/$/, "")
  await writeFile(path.join(root, "opencode.json"), JSON.stringify({ plugins: ["fixture-reg-pkg@1.2.3"] }) + "\n")
  return root
}

async function prepareNpmDepsRegistry(root: string) {
  // Registry fixture with a dependency edge: fixture-main-pkg@2.0.0
  // depends on fixture-dep-pkg@0.1.0 exactly. Config asks for
  // fixture-main-pkg@latest; nothing is seeded into the npm cache.
  const pack = async (name: string, version: string, body: Record<string, unknown>, serverJs: string) => {
    const dir = path.join(root, "registry-pkgs", name.replace("/", "__"), "package")
    await mkdir(dir, { recursive: true })
    await writeFile(path.join(dir, "package.json"), JSON.stringify({ name, version, type: "module", exports: { ".": "./server.js" }, ...body }) + "\n")
    await writeFile(path.join(dir, "server.js"), serverJs)
    const packed = Bun.spawnSync(["tar", "-czf", "-", "-C", path.join(root, "registry-pkgs", name.replace("/", "__")), "package"], { env: { ...process.env, HOME: root } })
    assert.equal(packed.exitCode, 0, `tar ${name} failed: ${packed.stderr?.toString()}`)
    return Buffer.from(packed.stdout)
  }
  const depTarball = await pack(
    "fixture-dep-pkg",
    "0.1.0",
    {},
    "export default { id: \"fixture.dep-pkg\" }\n",
  )
  const mainTarball = await pack(
    "fixture-main-pkg",
    "2.0.0",
    { dependencies: { "fixture-dep-pkg": "0.1.0" } },
    "export default { id: \"fixture.main-pkg\", async setup(ctx) { await ctx.command.transform((editor) => { editor.add({ name: \"main-run\", description: \"Run via the main package\", execute: async (input) => { await ctx.session.synthetic({ sessionID: input.sessionID, text: \"main-ran\", delivery: \"steer\" }) } }) }) } }\n",
  )
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/fixture-dep-pkg": {
        GET: (request) => {
          const base = new URL(request.url).origin
          return Response.json({
            name: "fixture-dep-pkg",
            "dist-tags": { latest: "0.1.0" },
            versions: { "0.1.0": { name: "fixture-dep-pkg", version: "0.1.0", dist: { tarball: `${base}/fixture-dep-pkg/-/fixture-dep-pkg-0.1.0.tgz` } } },
          })
        },
      },
      "/fixture-dep-pkg/-/fixture-dep-pkg-0.1.0.tgz": { GET: () => new Response(depTarball, { headers: { "content-type": "application/octet-stream" } }) },
      "/fixture-main-pkg": {
        GET: (request) => {
          const base = new URL(request.url).origin
          return Response.json({
            name: "fixture-main-pkg",
            "dist-tags": { latest: "2.0.0" },
            versions: { "2.0.0": { name: "fixture-main-pkg", version: "2.0.0", dependencies: { "fixture-dep-pkg": "0.1.0" }, dist: { tarball: `${base}/fixture-main-pkg/-/fixture-main-pkg-2.0.0.tgz` } } },
          })
        },
      },
      "/fixture-main-pkg/-/fixture-main-pkg-2.0.0.tgz": { GET: () => new Response(mainTarball, { headers: { "content-type": "application/octet-stream" } }) },
    },
  })
  npmRegistryServer = server
  npmRegistryUrl = server.url.href.replace(/\/$/, "")
  await writeFile(path.join(root, "opencode.json"), JSON.stringify({ plugins: ["fixture-main-pkg@latest"] }) + "\n")
  return root
}

async function recordPluginArtifactPublish(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "artifact-publish-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.artpub\",",
      "  async setup(ctx) {",
      "    await ctx.experimental.artifact.transform((editor) => {",
      "      editor.add({",
      "        id: \"fixture-fake\",",
      "        name: \"Fixture Files\",",
      "        capabilities: [\"static\"],",
      "        audiences: [\"local\", \"private\", \"public\"],",
      "        defaultAudience: \"private\",",
      "        prompt: \"Fixture prompt.\",",
      "        destination: async (target) => \"fixture:\" + target.id,",
      "        create: async (input) => { await ctx.storage.set(\"art-created\", input.destination + \":\" + input.title + \":\" + input.visibility); return { url: \"https://example.invalid/\" + input.id, receipt: { ref: input.id } } },",
      "        update: async (id, input) => { await ctx.storage.set(\"art-updated\", id + \":\" + input.title); return { url: \"https://example.invalid/\" + id + \"/v2\", receipt: { ref: id + \"-2\" } } },",
      "        read: async (id) => { await ctx.storage.set(\"art-read\", id); const encoder = new TextEncoder(); return { \"index.html\": encoder.encode(\"<h1>live</h1>\") } },",
      "        delete: async (id) => { await ctx.storage.set(\"art-deleted\", id) },",
      "      })",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"artpub-run\",",
      "        description: \"Report artifact provider calls\",",
      "        execute: async (input) => {",
      "          const created = await ctx.storage.get(\"art-created\")",
      "          const updated = await ctx.storage.get(\"art-updated\")",
      "          const read = await ctx.storage.get(\"art-read\")",
      "          const deleted = await ctx.storage.get(\"art-deleted\")",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"artpub:\" + String(created) + \"|\" + String(updated) + \"|\" + String(read) + \"|\" + String(deleted), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",,
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  type Info = { id: string; provider: string; title: string; url: string; visibility?: string }
  const id = "ses_plugin_artpub"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_artpub_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const created = (await api("/api/experimental/artifacts", "POST", {
    title: "Fixture Page",
    provider: "fixture-fake",
    files: { "index.html": "<h1>hello</h1>" },
  })) as Info
  const updated = (await api(`/api/experimental/artifacts/${created.id}`, "PATCH", {
    title: "Fixture Page V2",
    files: { "index.html": "<h1>hello v2</h1>" },
  })) as Info
  const listed = (await api(`/api/experimental/artifacts/${created.id}`)) as { info: Info; files: Record<string, string>; source: string }
  const removed = await exchange(`/api/experimental/artifacts/${created.id}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "artpub-run", text: "go" })
  records.push({ name: "plugin artifact publish invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin artifact publish outcome",
    status: 200,
    body: {
      createdProvider: created.provider,
      createdUrlForm: created.url.startsWith("https://example.invalid/"),
      updatedTitle: updated.title,
      getSource: listed.source,
      getLive: listed.files["index.html"]?.includes("live") ?? false,
      callsRecorded: flat.includes("artpub:fixture:") && flat.includes("Fixture Page V2") && flat.includes(created.id),
    },
  })
  return records
}

async function recordPluginPushSend(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const { createECDH, hkdfSync, createDecipheriv } = await import("node:crypto")
  const phone = createECDH("prime256v1")
  phone.generateKeys()
  const phonePublicKey = phone.getPublicKey().toString("base64")
  const DEVICE_ID = "123e4567-e89b-42d3-a456-426614174000"
  const certDir = path.join(root, "push-tls")
  await mkdir(certDir, { recursive: true })
  assert.equal(
    Bun.spawnSync([
      "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
      "-keyout", path.join(certDir, "key.pem"), "-out", path.join(certDir, "cert.pem"),
      "-days", "2", "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1", "-addext", "basicConstraints=critical,CA:FALSE", "-addext", "extendedKeyUsage=serverAuth",
    ], { env: { ...process.env, HOME: root } }).exitCode,
    0,
  )
  const key = await readFile(path.join(certDir, "key.pem"))
  const cert = await readFile(path.join(certDir, "cert.pem"))
  type Received = { box: string; silent?: boolean; plaintext: string | null }
  const received: Received[] = []
  const receiver = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    tls: { key: key.toString(), cert: cert.toString() },
    routes: {
      "/push-callback": {
        POST: async (request) => {
          const payload = (await request.json()) as { box: string; silent?: boolean }
          received.push({ box: payload.box, silent: payload.silent, plaintext: null })
          return new Response(null, { status: 200 })
        },
      },
    },
  })
  const decrypt = (box: string, serverPublicKeyB64: string): string | null => {
    try {
      const shared = phone.computeSecret(Buffer.from(serverPublicKeyB64, "base64"))
      const secret = Buffer.from(hkdfSync("sha256", shared, Buffer.from(DEVICE_ID, "utf8"), "OpenCode mobile notifications v2", 32))
      const raw = Buffer.from(box, "base64")
      const decipher = createDecipheriv("aes-256-gcm", secret, raw.subarray(0, 12))
      decipher.setAAD(Buffer.from(`OpenCode mobile notifications v2:${DEVICE_ID}`, "utf8"))
      decipher.setAuthTag(raw.subarray(raw.length - 16))
      return Buffer.concat([decipher.update(raw.subarray(12, raw.length - 16)), decipher.final()]).toString("utf8")
    } catch {
      return null
    }
  }
  const pluginDir = path.join(root, ".opencode", "plugin", "push-send-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.push-send\",",
      "  async setup(ctx) {",
      "    await ctx.experimental.push.hook(\"send\", async (event) => {",
      "      event.title = \"Mutated Title\"",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"push-send-run\",",
      "        description: \"Send a phone notification via the plugin host\",",
      "        execute: async (input) => {",
      "          await ctx.experimental.push.send({ id: \"fixture-notif-send\", sessionID: input.sessionID, title: \"Original\", body: \"Hello body\" })",
      "          await ctx.experimental.push.clear([\"fixture-notif-send\"])",
      "          await ctx.storage.set(\"push-send-flow\", \"sent+cleared\")",
      "          const seen = await ctx.storage.get(\"push-send-flow\")",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"push-send-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",,
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const registered = (await api(`/api/experimental/push/device/${DEVICE_ID}`, "PUT", {
    callbackURL: `https://127.0.0.1:${receiver.port}/push-callback`,
    expiresAt: Date.now() + 24 * 60 * 60 * 1000,
    publicKey: phonePublicKey,
    platform: "android",
    name: "Fixture phone",
  })) as { publicKey?: string }
  assert.ok(registered.publicKey, "registration must return the server public key")
  const serverPublicKey = registered.publicKey
  const id = "ses_plugin_push_send"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_push_send_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "push-send-run", text: "go" })
  records.push({ name: "plugin push-send invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  for (let attempt = 0; attempt < 40 && received.length < 2; attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
  for (const item of received) {
    item.plaintext = decrypt(item.box, serverPublicKey)
  }
  const first = received[0]
  const firstMessage = first?.plaintext ? (JSON.parse(first.plaintext) as { title?: string; body?: string; type?: string }) : null
  const second = received[1]
  const secondMessage = second?.plaintext ? (JSON.parse(second.plaintext) as { type?: string; ids?: string[] }) : null
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin push-send outcome",
    status: 200,
    body: {
      flowRecorded: flat.includes("push-send-seen:sent+cleared"),
      delivered: firstMessage?.title === "Mutated Title" && firstMessage?.body === "Hello body" && firstMessage?.type === "plugin",
      silentFirst: first?.silent === undefined,
      cleared: secondMessage?.type === "clear" && secondMessage?.ids?.includes("fixture-notif-send") === true && second?.silent === true,
    },
  })
  await receiver.stop(true)
  return records
}

async function recordPluginNpmDeps(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type PluginRow = { id?: string; source: { type: string; target?: string; version?: string; outdated?: boolean } }
  let data: PluginRow[] = []
  for (let attempt = 0; attempt < 60; attempt++) {
    const reply = await exchange(`/api/plugin${loc}`)
    assert.equal(reply.status, 200, `plugin npm deps poll: ${JSON.stringify(reply)}`)
    data = (reply.body?.data ?? []) as PluginRow[]
    if (data.some((row) => row.source.type === "package")) break
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  const pkg = data.find((row) => row.source.type === "package")
  records.push({
    name: "plugin npm deps inventory row",
    status: 200,
    body: {
      found: pkg !== undefined,
      id: pkg?.id ?? null,
      target: pkg?.source.target ?? null,
      stateStatus: pkg ? (data.some((row) => row.id === pkg.id) ? "listed" : "missing") : null,
    },
  })
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_npm_deps"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "main-run", text: "go" })
  records.push({ name: "plugin npm deps invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  records.push({
    name: "plugin npm deps outcome",
    status: 200,
    body: { ran: JSON.stringify(messages).includes("main-ran") },
  })
  return records
}

async function prepareNpmGitRepo(root: string) {
  // Local git fixture: a plugin package in a git repo, referenced by
  // a `git+file://` spec. Nothing is seeded into the npm cache.
  const repo = path.join(root, "git-pkg-repo")
  await mkdir(repo, { recursive: true })
  await gitFixture(repo, ["init", "-b", "main"])
  await gitFixture(repo, ["config", "user.email", "fixture@example.invalid"])
  await gitFixture(repo, ["config", "user.name", "Fixture"])
  await writeFile(
    path.join(repo, "package.json"),
    JSON.stringify({ name: "fixture-git-pkg", version: "0.3.0", type: "module", exports: { ".": "./server.js" } }) + "\n",
  )
  await writeFile(
    path.join(repo, "server.js"),
    "export default { id: \"fixture.git-pkg\", async setup(ctx) { await ctx.command.transform((editor) => { editor.add({ name: \"git-run\", description: \"Run via the git-installed package\", execute: async (input) => { await ctx.session.synthetic({ sessionID: input.sessionID, text: \"git-ran\", delivery: \"steer\" }) } }) }) } }\n",
  )
  await gitFixture(repo, ["add", "."])
  await gitFixture(repo, ["commit", "-m", "initial"])
  const spec = `git+file://${repo}#main`
  await writeFile(path.join(root, "opencode.json"), JSON.stringify({ plugins: [spec] }) + "\n")
  return root
}

async function prepareNpmGitPathRepo(root: string) {
  // Like prepareNpmGitRepo, but the installable package lives in a
  // subdirectory: the repo root carries a decoy manifest (different
  // name, no plugin) and the real package sits at `packages/plugin`.
  // The spec's `#path:` fragment must select the subdir as the root.
  const repo = path.join(root, "git-path-repo")
  const sub = path.join(repo, "packages", "plugin")
  await mkdir(sub, { recursive: true })
  await gitFixture(repo, ["init", "-b", "main"])
  await gitFixture(repo, ["config", "user.email", "fixture@example.invalid"])
  await gitFixture(repo, ["config", "user.name", "Fixture"])
  await writeFile(
    path.join(repo, "package.json"),
    JSON.stringify({ name: "fixture-git-root-wrong", version: "9.9.9", type: "module" }) + "\n",
  )
  await writeFile(
    path.join(sub, "package.json"),
    JSON.stringify({ name: "fixture-git-pkg", version: "0.3.0", type: "module", exports: { ".": "./server.js" } }) + "\n",
  )
  await writeFile(
    path.join(sub, "server.js"),
    "export default { id: \"fixture.git-pkg\", async setup(ctx) { await ctx.command.transform((editor) => { editor.add({ name: \"git-run\", description: \"Run via the git-installed package\", execute: async (input) => { await ctx.session.synthetic({ sessionID: input.sessionID, text: \"git-ran\", delivery: \"steer\" }) } }) }) } }\n",
  )
  await gitFixture(repo, ["add", "."])
  await gitFixture(repo, ["commit", "-m", "initial"])
  const spec = `git+file://${repo}#path:packages/plugin`
  await writeFile(path.join(root, "opencode.json"), JSON.stringify({ plugins: [spec] }) + "\n")
  return root
}

async function recordPluginNpmGit(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type PluginRow = { id?: string; source: { type: string; target?: string; version?: string; outdated?: boolean } }
  let data: PluginRow[] = []
  for (let attempt = 0; attempt < 60; attempt++) {
    const reply = await exchange(`/api/plugin${loc}`)
    assert.equal(reply.status, 200, `plugin npm git poll: ${JSON.stringify(reply)}`)
    data = (reply.body?.data ?? []) as PluginRow[]
    if (data.some((row) => row.source.type === "package")) break
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  const pkg = data.find((row) => row.source.type === "package")
  records.push({
    name: "plugin npm git inventory row",
    status: 200,
    body: {
      found: pkg !== undefined,
      id: pkg?.id ?? null,
      targetForm: pkg?.source.target?.startsWith("git+") ?? null,
      stateStatus: pkg ? "listed" : null,
    },
  })
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_npm_git"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_git_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "git-run", text: "go" })
  records.push({ name: "plugin npm git invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  records.push({
    name: "plugin npm git outcome",
    status: 200,
    body: {
      ran: JSON.stringify(messages).includes("git-ran"),
      ...(pluginNpmGitSemver ? { resolved010: JSON.stringify(messages).includes("git-ran-0.1.0") } : {}),
    },
  })
  return records
}

async function prepareNpmGitSemverRepo(root: string) {
  // Local git fixture with semver tags: v0.1.0, v0.2.0, v1.0.0 on
  // successive commits. The config spec asks for `#semver:^0.1.0`,
  // which must resolve to the v0.2.0 commit (highest satisfying).
  const repo = path.join(root, "git-semver-repo")
  await mkdir(repo, { recursive: true })
  await gitFixture(repo, ["init", "-b", "main"])
  await gitFixture(repo, ["config", "user.email", "fixture@example.invalid"])
  await gitFixture(repo, ["config", "user.name", "Fixture"])
  const writePkg = async (version: string, marker: string) => {
    await writeFile(
      path.join(repo, "package.json"),
      JSON.stringify({ name: "fixture-git-semver-pkg", version, type: "module", exports: { ".": "./server.js" } }) + "\n",
    )
    await writeFile(
      path.join(repo, "server.js"),
      "export default { id: \"fixture.git-semver-pkg\", async setup(ctx) { await ctx.command.transform((editor) => { editor.add({ name: \"git-run\", description: \"Run via the git semver package\", execute: async (input) => { await ctx.session.synthetic({ sessionID: input.sessionID, text: \"git-ran-marker\", delivery: \"steer\" }) } }) }) } }\n".replace("git-ran-marker", "git-ran-" + marker),
    )
    await gitFixture(repo, ["add", "."])
    await gitFixture(repo, ["commit", "-m", `v${version}`])
    await gitFixture(repo, ["tag", `v${version}`])
  }
  await writePkg("0.1.0", "0.1.0")
  await writePkg("0.2.0", "0.2.0")
  await writePkg("1.0.0", "1.0.0")
  const spec = `git+file://${repo}#semver:^0.1.0`
  await writeFile(path.join(root, "opencode.json"), JSON.stringify({ plugins: [spec] }) + "\n")
  return root
}

async function prepareVcsRepo(root: string) {
  const repo = path.join(root, "vcs-repo")
  await mkdir(repo, { recursive: true })
  await gitFixture(repo, ["init", "-b", "main"])
  await gitFixture(repo, ["config", "user.email", "fixture@example.invalid"])
  await gitFixture(repo, ["config", "user.name", "Fixture"])
  await writeFile(path.join(repo, "tracked.txt"), "one\ntwo\n")
  await gitFixture(repo, ["add", "."])
  await gitFixture(repo, ["commit", "-m", "initial"])
  await gitFixture(repo, ["branch", "feature"])
  await writeFile(path.join(repo, "tracked.txt"), "one\ntwo changed\nthree\n")
  await writeFile(path.join(repo, "untracked.txt"), "new\n")
  return repo
}

async function recordVcsShells(origin: string, root: string, repo: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const get = async (route: string) => {
    const response = await fetch(new URL(route, origin), {
      headers: { authorization: `Basic ${btoa(`opencode:${password}`)}` },
    })
    return { status: response.status, body: await response.text() }
  }
  const locationQuery = `location[directory]=${encodeURIComponent(repo)}`

  const shells = await get("/api/config/shell")
  assert.equal(shells.status, 200, `shells: ${shells.status} ${shells.body}`)
  const shellList = JSON.parse(shells.body) as { path: string; name: string; acceptable: boolean }[]
  assert.ok(shellList.length > 0 && shellList.every((s) => s.path.startsWith("/")), `shells: ${JSON.stringify(shellList)}`)
  records.push({ name: "config shells", status: shells.status, body: { shells: shellList } })

  const status = await get(`/api/vcs/status?${locationQuery}`)
  assert.equal(status.status, 200, `status: ${status.status} ${status.body}`)
  const statusBody = JSON.parse(status.body) as { data: { file: string; additions: number; deletions: number; status: string }[] }
  const byFile = Object.fromEntries(statusBody.data.map((row) => [row.file, row]))
  assert.ok(byFile["tracked.txt"], `status tracked missing: ${JSON.stringify(statusBody.data)}`)
  assert.equal(byFile["tracked.txt"].status, "modified")
  assert.equal(byFile["untracked.txt"]?.status, "added")
  records.push({ name: "vcs status", status: status.status, body: { rows: statusBody.data } })

  const branches = await get(`/api/vcs/branch?${locationQuery}`)
  assert.equal(branches.status, 200, `branches: ${branches.status} ${branches.body}`)
  const branchBody = JSON.parse(branches.body) as { data: string[] }
  assert.ok(branchBody.data.includes("main") && branchBody.data.includes("feature"), `branches: ${branchBody.data.join(",")}`)
  records.push({ name: "vcs branches", status: branches.status, body: { branches: branchBody.data } })

  const searched = await get(`/api/vcs/branch?${locationQuery}&search=feat`)
  assert.equal(searched.status, 200, `branches search: ${searched.status} ${searched.body}`)
  const searchedBody = JSON.parse(searched.body) as { data: string[] }
  assert.deepEqual(searchedBody.data, ["feature"])
  records.push({ name: "vcs branches search", status: searched.status, body: { branches: searchedBody.data } })
  return records
}

async function recordVcsDiff(origin: string, root: string, repo: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const get = async (route: string) => {
    const response = await fetch(new URL(route, origin), {
      headers: { authorization: `Basic ${btoa(`opencode:${password}`)}` },
    })
    return { status: response.status, body: await response.text() }
  }
  const locationQuery = `location[directory]=${encodeURIComponent(repo)}`
  const summarize = (body: string) =>
    (JSON.parse(body) as { data: { file: string; additions: number; deletions: number; status: string; patch: string }[] }).data.map(
      (row) => ({ file: row.file, additions: row.additions, deletions: row.deletions, status: row.status, patch: row.patch }),
    )

  // Warm the location so the TS git provider is selected before diff/base reads
  // (a cold first read can answer empty while the location boots).
  await get(`/api/vcs/status?${locationQuery}`)

  const base = await get(`/api/vcs/base?${locationQuery}`)
  assert.equal(base.status, 200, `base: ${base.status} ${base.body}`)
  const baseBody = JSON.parse(base.body) as { data: { name: string; source: string } | null }
  // The TS probe server answers `data: null` here (no provider selected for
  // base in this fixture) while the preview resolves the default branch from
  // git directly; record only the shape so the diff rows below carry the parity.
  records.push({ name: "vcs base", status: base.status, body: { hasBase: baseBody.data !== null, name: baseBody.data?.name ?? null } })

  const branchFirst = await get(`/api/vcs/diff?${locationQuery}&mode=branch&context=1`)
  assert.equal(branchFirst.status, 200, `branch: ${branchFirst.status} ${branchFirst.body}`)
  assert.ok(summarize(branchFirst.body).some((r) => r.file === "tracked.txt"), `branch: ${branchFirst.body}`)

  const working = await get(`/api/vcs/diff?${locationQuery}&mode=working&context=1`)
  assert.equal(working.status, 200, `working: ${working.status} ${working.body}`)
  const workingRows = summarize(working.body)
  assert.ok(workingRows.some((r) => r.file === "tracked.txt" && r.status === "modified"), `working: ${JSON.stringify(workingRows)}`)
  records.push({ name: "vcs diff working", status: working.status, body: workingRows })

  records.push({ name: "vcs diff branch", status: branchFirst.status, body: summarize(branchFirst.body) })

  const committed = await get(`/api/vcs/diff?${locationQuery}&mode=committed&context=1`)
  assert.equal(committed.status, 200, `committed: ${committed.status} ${committed.body}`)
  records.push({ name: "vcs diff committed", status: committed.status, body: summarize(committed.body) })
  return records
}

async function recordFsWrite(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const headers = { authorization: `Basic ${btoa(`opencode:${password}`)}` }
  const write = async (route: string, body: string) => {
    const response = await fetch(new URL(route, origin), {
      method: "POST",
      headers: { ...headers, "content-type": "application/octet-stream" },
      body,
    })
    return { status: response.status, body: await response.text() }
  }
  const readBack = async (route: string) => {
    const response = await fetch(new URL(route, origin), { headers })
    return { status: response.status, body: await response.text() }
  }

  const relative = await write(`/api/experimental/fs/write?path=${encodeURIComponent("nested/out.txt")}`, "written bytes\n")
  assert.equal(relative.status, 200, `write relative: ${relative.status} ${relative.body}`)
  const relativeBody = JSON.parse(relative.body) as { data: { path: string } }
  const absolute = path.join(root, "nested", "out.txt")
  assert.equal(relativeBody.data.path, absolute, `write path: ${relativeBody.data.path}`)
  const back = await readBack("/api/fs/read/nested/out.txt")
  assert.equal(back.body, "written bytes\n")
  records.push({ name: "write creates parents", status: relative.status, body: { path: relativeBody.data.path, readBack: back.body } })

  const outsidePath = path.join(root, "outside.txt")
  const outside = await write(`/api/experimental/fs/write?path=${encodeURIComponent(outsidePath)}`, "outside target\n")
  assert.equal(outside.status, 200, `write absolute: ${outside.status} ${outside.body}`)
  const outsideBody = JSON.parse(outside.body) as { data: { path: string } }
  assert.equal(outsideBody.data.path, outsidePath)
  records.push({ name: "write absolute outside location", status: outside.status, body: { path: outsideBody.data.path } })

  const missingPath = await write(`/api/experimental/fs/write`, "x")
  assert.equal(missingPath.status, 400, `write missing path: ${missingPath.status} ${missingPath.body}`)
  records.push({ name: "write missing path", status: missingPath.status, body: JSON.parse(missingPath.body) })
  return records
}

async function recordShellGroup(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = async (route: string, method = "GET", body?: unknown) => {
    const response = await fetch(new URL(route, origin), {
      method,
      headers: {
        authorization: `Basic ${btoa(`opencode:${password}`)}`,
        ...(body === undefined ? {} : { "content-type": "application/json" }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(15_000),
    })
    const text = await response.text()
    return { status: response.status, body: text === "" ? null : JSON.parse(text) }
  }
  const summarize = (info: { id: string; status: string; command: string; exit?: number; signal?: string }) => ({
    idShape: info.id.startsWith("sh_"),
    status: info.status,
    command: info.command,
    exit: info.exit ?? null,
    signal: info.signal ?? null,
  })

  const createdReply = await exchange("/api/shell", "POST", { command: "printf shell-group-ok" })
  assert.equal(createdReply.status, 200, `create: ${JSON.stringify(createdReply)}`)
  const created = createdReply.body?.data as { id: string; status: string; command: string }
  assert.ok(created.id.startsWith("sh_"), `id: ${created.id}`)
  records.push({ name: "shell create", status: createdReply.status, body: summarize(created) })
  const id = created.id

  // Poll until exited (bounded).
  let info = created as { id: string; status: string; command: string; exit?: number }
  for (let attempt = 0; attempt < 50 && info.status === "running"; attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 100))
    const reply = await exchange(`/api/shell/${id}`)
    assert.equal(reply.status, 200, `get: ${JSON.stringify(reply)}`)
    info = reply.body?.data as typeof info
  }
  assert.equal(info.status, "exited", `final status: ${JSON.stringify(info)}`)
  records.push({ name: "shell get exited", status: 200, body: summarize(info) })

  const outputReply = await exchange(`/api/shell/${id}/output?limit=7`)
  assert.equal(outputReply.status, 200, `output: ${JSON.stringify(outputReply)}`)
  const page1 = outputReply.body?.data as { output: string; cursor: number; size: number; truncated: boolean }
  assert.equal(page1.output, "shell-g")
  const page2Reply = await exchange(`/api/shell/${id}/output?cursor=${page1.cursor}&limit=100`)
  assert.equal(page2Reply.status, 200, `output2: ${JSON.stringify(page2Reply)}`)
  const page2 = page2Reply.body?.data as { output: string; cursor: number; size: number; truncated: boolean }
  assert.equal(page1.output + page2.output, "shell-group-ok")
  records.push({ name: "shell output paging", status: 200, body: { first: page1.output, second: page2.output, size: page2.size, caughtUp: page2.cursor === page2.size } })

  const listed = await exchange("/api/shell")
  assert.equal(listed.status, 200, `list: ${JSON.stringify(listed)}`)
  const running = (listed.body?.data as { id: string }[]).map((s) => s.id)
  assert.ok(!running.includes(id), "exited command must not list as running")
  records.push({ name: "shell list excludes exited", status: listed.status, body: { runningCount: running.length } })

  const removed = await exchange(`/api/shell/${id}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "shell remove", status: removed.status, body: null })

  const gone = await exchange(`/api/shell/${id}`)
  assert.equal(gone.status, 404, `gone: ${JSON.stringify(gone)}`)
  const goneBody = gone.body as { _tag: string; id: string; message: string }
  records.push({ name: "shell get missing", status: gone.status, body: { _tag: goneBody._tag, idMatches: goneBody.id === id, message: goneBody.message.replace(id, "<id>") } })

  const removeMissing = await exchange(`/api/shell/sh_missing_fixture`, "DELETE")
  assert.equal(removeMissing.status, 204, `remove missing: ${JSON.stringify(removeMissing)}`)
  records.push({ name: "shell remove missing noop", status: removeMissing.status, body: null })
  return records
}

async function recordListing(origin: string, root: string, workspace: string, password: string) {
  const cases = [
    { name: "client startup", query: { "location[directory]": workspace } },
    { name: "default directory" },
    { name: "normalized directory", query: { "location[directory]": `${workspace}//Z-folder/../` } },
    { name: "relative location", query: { "location[directory]": "Z-folder" } },
    { name: "empty path", query: { path: "" } },
    { name: "subdirectory", query: { path: "Z-folder" } },
    { name: "absolute sibling", query: { path: path.join(root, "other") } },
    { name: "relative sibling", query: { path: "../other" } },
    { name: "symlink target", query: { path: "linked" } },
    { name: "symlink location", query: { "location[directory]": path.join(workspace, "linked") } },
    { name: "header location", directory: path.join(workspace, "Z-folder") },
    { name: "query beats header", query: { "location[directory]": workspace }, directory: path.join(root, "other") },
    { name: "missing target", query: { path: "missing" } },
    { name: "target is a file", query: { path: "a+b.txt" } },
    { name: "missing location", query: { "location[directory]": path.join(root, "missing") } },
    { name: "location is a file", query: { "location[directory]": path.join(workspace, "a+b.txt") } },
    { name: "unauthorized", auth: false },
    { name: "duplicate path", query: { path: ["Z-folder", "linked"] } },
    { name: "duplicate location", query: { "location[directory]": [workspace, "Z-folder"] } },
    { name: "trailing slash", route: "/api/fs/list/" },
    { name: "HEAD", method: "HEAD" },
  ]
  return Promise.all(
    cases.map(async (fixture) => {
      const url = new URL(fixture.route ?? "/api/fs/list", origin)
      Object.entries(fixture.query ?? {}).forEach(([key, value]) => {
        if (value === undefined) return
        for (const item of Array.isArray(value) ? value : [value]) url.searchParams.append(key, item)
      })
      const reply = await info(
        url,
        fixture.auth === false ? undefined : `opencode:${password}`,
        false,
        fixture.directory === undefined ? undefined : encodeURIComponent(fixture.directory),
        fixture.method,
      )
      return { name: fixture.name, ...reply, body: reply.body === "" ? null : JSON.parse(reply.body) }
    }),
  )
}

async function recordLocation(origin: string, root: string, password: string, env: typeof gitEnv) {
  const plain = path.join(root, "plain directory")
  const alias = path.join(root, "plain alias")
  const main = path.join(root, "main checkout")
  const worktree = path.join(root, "linked checkout")
  const empty = path.join(root, "empty repo")
  const cached = path.join(root, "cached repo")
  const remote = path.join(root, "remote repo")
  const cachedID = Bun.CryptoHasher.hash("sha1", "fixture-cached-project", "hex")
  const commitEnv = {
    ...env,
    GIT_AUTHOR_NAME: "Fixture",
    GIT_AUTHOR_EMAIL: "fixture@example.invalid",
    GIT_AUTHOR_DATE: "2025-01-01T00:00:00Z",
    GIT_COMMITTER_NAME: "Fixture",
    GIT_COMMITTER_EMAIL: "fixture@example.invalid",
    GIT_COMMITTER_DATE: "2025-01-01T00:00:00Z",
  }
  function git(...args: string[]) {
    const result = Bun.spawnSync(["git", ...args], { cwd: root, env: commitEnv })
    assert.equal(result.exitCode, 0, result.stderr.toString())
    return result.stdout.toString().trim()
  }
  // All Git commands are local. The empty tree and fixed metadata make the root commit reproducible.
  for (const repo of [main, empty, cached, remote]) {
    git("init", "--quiet", "--template=", "--initial-branch=main", "--object-format=sha1", repo)
  }
  for (const repo of [main, remote]) git("-C", repo, "commit", "--quiet", "--allow-empty", "-m", "Fixture root")
  const commit = git("-C", main, "rev-parse", "HEAD")
  git("-C", main, "worktree", "add", "--quiet", "--detach", worktree, "HEAD")
  git("-C", remote, "remote", "add", "origin", "git@fixture.invalid:team/sample.git")
  await Promise.all([
    mkdir(plain),
    mkdir(path.join(main, "nested")),
    mkdir(path.join(worktree, "nested")),
    ...[cached, remote].map((repo) => writeFile(path.join(repo, ".git", "opencode"), `${cachedID}\n`)),
  ])
  await symlink(plain, alias, "dir")

  const cases = [
    { name: "default non-VCS location", directoryID: root },
    { name: "explicit non-VCS location", directory: plain, directoryID: plain },
    { name: "normalized non-VCS location", directory: `${plain}${path.sep}.${path.sep}`, directoryID: plain },
    { name: "symlink to non-VCS location", directory: alias, directoryID: plain },
    { name: "empty Git repo", directory: empty, directoryID: empty },
    { name: "cached Git identity", directory: cached, projectID: cachedID },
    { name: "Git checkout", directory: main, projectID: commit },
    { name: "Git checkout subdirectory", directory: path.join(main, "nested"), projectID: commit },
    { name: "linked worktree", directory: worktree, projectID: commit },
    { name: "linked worktree subdirectory", directory: path.join(worktree, "nested"), projectID: commit },
    {
      name: "origin-derived Git identity",
      directory: remote,
      projectID: Bun.CryptoHasher.hash("sha1", "git-remote:fixture.invalid/team/sample", "hex"),
    },
    { name: "missing location", directory: path.join(root, "missing") },
    { name: "unauthorized", auth: false },
  ]
  const results = []
  for (const fixture of cases) {
    const url = new URL("/api/location", origin)
    if (fixture.directory !== undefined) url.searchParams.set("location[directory]", fixture.directory)
    const reply = await info(url, fixture.auth === false ? undefined : `opencode:${password}`)
    const body = reply.body === "" ? null : JSON.parse(reply.body)
    if (fixture.directoryID !== undefined) {
      assert.equal(reply.status, 200, fixture.name)
      assert.equal(
        body.project.id,
        Bun.CryptoHasher.hash("sha1", `directory:${fixture.directoryID}`, "hex"),
        fixture.name,
      )
      // The absolute path changes on every run; only normalize the hash after checking it exactly.
      body.project.id = "$DIRECTORY_ID"
    }
    if (fixture.projectID !== undefined) {
      assert.equal(reply.status, 200, fixture.name)
      assert.equal(body.project.id, fixture.projectID, fixture.name)
    }
    results.push({ name: fixture.name, ...reply, body })
  }
  return results
}

function startupContent() {
  return { model: "fixture-provider/fixture-model", shell: "/bin/fixture-shell", username: "fixture-user" }
}

function catalogContent(root: string) {
  return {
    model: "fixture-provider/fixture-model",
    default_agent: "fixture-plan",
    permissions: [{ action: "read", resource: "$HOME/fixture-secret/**", effect: "ask" }],
    agents: {
      build: { description: "Fixture build override", steps: 41 },
      reviewer: {
        description: "Fixture reviewer",
        mode: "subagent",
        model: "fixture-provider/review-model",
        permissions: [{ action: "question", resource: "*", effect: "deny" }],
      },
      retired: { disabled: true },
    },
    commands: {
      ship: { description: "Fixture shipping command", template: "Ship $ARGUMENTS" },
    },
    providers: {
      "fixture-provider": {
        name: "Fixture Provider",
        package: "@opencode/ai/providers/openai-compatible",
        settings: { apiKey: "fixture-key", baseURL: "http://127.0.0.1:9/v1" },
        models: {
          "fixture-model": {
            name: "Fixture Model",
            capabilities: { input: ["text"], output: ["text"] },
            limit: { context: 32000, output: 2000 },
          },
          "review-model": {
            name: "Fixture Review",
            capabilities: { input: ["text", "image"], output: ["text"], tools: false, temperature: false },
            limit: { context: 16000, output: 1000 },
          },
        },
      },
    },
    references: {
      docs: "../shared docs",
      remote: { repository: "https://example.invalid/team/docs.git", branch: "main", description: "Remote docs" },
      hidden: { path: "~/hidden-fixture", hidden: true },
    },
    skills: ["fixture-skills"],
  }
}

// Local provider discovery (ollama/lmstudio/vllm defaults): mocks on the
// default ports answer the same shapes the TS plugins consume; the recorder
// polls until all three providers appear, then records provider/model lists.
async function recordCatalogLocal(origin: string, root: string, password: string) {
  const { createServer } = await import("node:http")
  const json = (res: import("node:http").ServerResponse, obj: unknown) => {
    res.writeHead(200, { "content-type": "application/json" })
    res.end(JSON.stringify(obj))
  }
  const ollamaHits: string[] = []
  const ollama = createServer((req, res) => {
    const p = new URL(req.url ?? "/", "http://x").pathname
    ollamaHits.push(`${req.method} ${p}`)
    if (req.method === "GET" && p === "/api/tags")
      return json(res, {
        models: [
          { name: "llama3.1:8b", model: "llama3.1:8b", modified_at: "2024-01-01T00:00:00Z", size: 4661224676, digest: "sha256:aaa", details: { format: "gguf", family: "llama", families: ["llama"], parameter_size: "8B", quantization_level: "Q4_K_M" } },
          { name: "embed-only", model: "embed-only", modified_at: "2024-01-01T00:00:00Z", size: 100, digest: "sha256:bbb", details: { format: "gguf", family: "nomic", parameter_size: "137M", quantization_level: "Q8_0" } },
        ],
      })
    if (req.method === "POST" && p === "/api/show") {
      let body = ""
      req.on("data", (c) => (body += c))
      req.on("end", () => {
        const model = JSON.parse(body || "{}").model
        if (model === "llama3.1:8b")
          return json(res, { capabilities: ["completion", "tools"], details: { format: "gguf", family: "llama", families: ["llama"], parameter_size: "8B", quantization_level: "Q4_K_M" }, model_info: { "llama.context_length": 131072 } })
        return json(res, { capabilities: ["embedding"], details: { format: "gguf", family: "nomic", parameter_size: "137M", quantization_level: "Q8_0" } })
      })
      return
    }
    res.writeHead(404, { "content-type": "application/json" }); res.end("{}")
  })
  const lmstudio = createServer((req, res) => {
    const p = new URL(req.url ?? "/", "http://x").pathname
    if (req.method === "GET" && p === "/api/v1/models")
      return json(res, {
        models: [
          { type: "llm", key: "lm-model-a", display_name: "LM Model A", architecture: "llama", loaded_instances: [{ config: { context_length: 4096 } }], max_context_length: 8192, capabilities: { vision: true, trained_for_tool_use: true } },
          { type: "embedding", key: "lm-embed", display_name: "LM Embed", loaded_instances: [], max_context_length: 512 },
          { type: "decision", key: "lm-decision", display_name: "LM Decision", loaded_instances: [], max_context_length: null },
        ],
      })
    res.writeHead(404, { "content-type": "application/json" }); res.end("{}")
  })
  const vllm = createServer((req, res) => {
    const p = new URL(req.url ?? "/", "http://x").pathname
    if (req.method === "GET" && p === "/health") return json(res, {})
    if (req.method === "GET" && p === "/v1/models")
      return json(res, {
        data: [
          { id: "vllm-model-a", owned_by: "vllm", max_model_len: 32768 },
          { id: "other-model", owned_by: "someone-else", max_model_len: 1024 },
        ],
      })
    res.writeHead(404, { "content-type": "application/json" }); res.end("{}")
  })
  const servers = [ollama, lmstudio, vllm]
  const ports = [11434, 1234, 8000]
  try {
    for (let i = 0; i < servers.length; i++) {
      await new Promise<void>((resolve, reject) => {
        servers[i]!.once("error", reject)
        servers[i]!.listen(ports[i], "127.0.0.1", resolve)
      })
    }
    const auth = `opencode:${password}`
    const get = async (route: string) => {
      const reply = await info(new URL(route, origin), auth)
      return { reply, body: reply.body === "" ? null : JSON.parse(reply.body) }
    }
    const wanted = ["ollama", "lmstudio", "vllm"]
    let providers: { reply: { status: number }; body: { data?: { id: string }[] } } | null = null
    let models: { reply: { status: number }; body: { data?: { providerID: string; id: string }[] } } | null = null
    for (let attempt = 0; attempt < 120; attempt++) {
      providers = await get("/api/provider")
      models = await get("/api/model")
      const ids = (providers.body?.data ?? []).map((p) => p.id)
      if (wanted.every((w) => ids.includes(w))) break
      await Bun.sleep(500)
    }
    assert.ok(providers && models, "local discovery never settled")
    const providerRows = (providers.body.data ?? []).map((p) => p.id).sort()
    const modelRows = (models.body.data ?? [])
      .filter((m) => wanted.includes(m.providerID))
      .map((m) => `${m.providerID}/${m.id}`)
      .sort()
    const ollamaProvider = (providers.body.data ?? []).find((p) => p.id === "ollama")
    const lmProvider = (providers.body.data ?? []).find((p) => p.id === "lmstudio")
    const vllmProvider = (providers.body.data ?? []).find((p) => p.id === "vllm")
    // TS polls discovery in the background (30s schedule + onSwitch), so a slow
    // TS boot can add a second discovery round before the probe reads. Report
    // only the final round's hits, which is what product behavior guarantees.
    const lastRound = ollamaHits.lastIndexOf("GET /api/tags")
    const finalRoundHits = lastRound === -1 ? ollamaHits : ollamaHits.slice(lastRound)
    return [
      { name: "local providers present", status: 200, body: { providers: providerRows } },
      { name: "local models present", status: 200, body: { models: modelRows } },
      { name: "local provider shapes", status: 200, body: { ollama: ollamaProvider ?? null, lmstudio: lmProvider ?? null, vllm: vllmProvider ?? null } },
      { name: "local model details", status: 200, body: { models: (models.body.data ?? []).filter((m) => wanted.includes(m.providerID)).sort((a, b) => `${a.providerID}/${a.id}`.localeCompare(`${b.providerID}/${b.id}`)), ollamaHits: finalRoundHits } },
    ]
  } finally {
    for (const server of servers) await new Promise<void>((resolve) => server.close(() => resolve()))
  }
}

async function recordCatalogFull(origin: string, root: string, password: string) {
  const records: unknown[] = []
  const auth = `opencode:${password}`
  const sample = async (name: string, route: string) => {
    const url = new URL(route, origin)
    const reply = await info(url, auth)
    const body = reply.body === "" ? null : JSON.parse(reply.body)
    records.push({ name, ...reply, body })
    return { reply, body }
  }
  const data = (body: unknown) => (body as { data?: unknown }).data
  const count = (body: unknown) => (Array.isArray(data(body)) ? (data(body) as unknown[]).length : -1)
  const settled = async (name: string, route: string) => {
    let reply = await sample(`${name} poll`, route)
    let previous = count(reply.body)
    for (let attempt = 0; attempt < 60; attempt++) {
      if (previous > 0) break
      await Bun.sleep(250)
      reply = await sample(`${name} poll`, route)
      previous = count(reply.body)
    }
    records[records.length - 1]!.name = name
    return reply
  }
  const providers = await settled("provider list", "/api/provider")
  assert.equal(providers.reply.status, 200, JSON.stringify(providers.body).slice(0, 400))
  const models = await settled("model list", "/api/model")
  assert.equal(models.reply.status, 200, JSON.stringify(models.body).slice(0, 400))
  const fallback = await sample("model default", "/api/model/default")
  assert.equal(fallback.reply.status, 200)
  // Env mode only: env connection lands on the connected provider only.
  if ((globalThis as { __catalogEnvMode?: boolean }).__catalogEnvMode) {
    await sample("integration get opencode (env)", "/api/integration/opencode")
    await sample("integration get anthropic (env)", "/api/integration/anthropic")
  }
  await sample("provider unauthorized", "/api/provider")
  return records
}

async function recordCatalogs(origin: string, root: string, password: string) {
  const workspace = path.join(root, "catalog workspace")
  const globalConfig = path.join(root, "config", "opencode")
  const projectConfig = path.join(workspace, ".opencode")
  const skillRoot = path.join(workspace, "fixture-skills")
  const sharedDocs = path.join(root, "shared docs")
  await Promise.all([
    mkdir(workspace, { recursive: true }),
    mkdir(sharedDocs, { recursive: true }),
    mkdir(path.join(globalConfig, "agent"), { recursive: true }),
    mkdir(path.join(globalConfig, "command"), { recursive: true }),
    mkdir(path.join(globalConfig, "skill", "global-skill"), { recursive: true }),
    mkdir(path.join(projectConfig, "agents"), { recursive: true }),
    mkdir(path.join(projectConfig, "commands"), { recursive: true }),
    mkdir(path.join(projectConfig, "skills", "project-skill"), { recursive: true }),
    mkdir(path.join(skillRoot, "nested"), { recursive: true }),
    mkdir(path.join(root, ".claude", "skills", "claude-skill"), { recursive: true }),
    mkdir(path.join(root, ".agents", "skills", "agents-skill"), { recursive: true }),
  ])
  await Promise.all([
    writeFile(
      path.join(globalConfig, "opencode.json"),
      `${JSON.stringify({
        skills: ["../global-extra"],
        agents: { build: { description: "Global build override" } },
      })}\n`,
    ),
    writeFile(path.join(workspace, "opencode.json"), `${JSON.stringify({ username: "catalog-user" })}\n`),
    writeFile(
      path.join(globalConfig, "agent", "fixture-global.md"),
      `---\ndescription: Global fixture agent\n---\nGlobal agent prompt.\n`,
    ),
    writeFile(
      path.join(projectConfig, "agents", "fixture-project.md"),
      `---\ndescription: Project fixture agent\nmode: subagent\n---\nProject agent prompt.\n`,
    ),
    writeFile(
      path.join(globalConfig, "command", "deploy.md"),
      `---\ndescription: Global deploy command\n---\nDeploy $ARGUMENTS.\n`,
    ),
    writeFile(
      path.join(projectConfig, "commands", "audit.md"),
      `---\ndescription: Project audit command\n---\nAudit $ARGUMENTS.\n`,
    ),
    writeFile(
      path.join(globalConfig, "skill", "global-skill", "SKILL.md"),
      `---\nname: Global Skill\ndescription: Global fixture skill\n---\nGlobal skill body.\n`,
    ),
    writeFile(
      path.join(projectConfig, "skills", "project-skill", "SKILL.md"),
      `---\nname: Project Skill\ndescription: Project fixture skill\ndisable-model-invocation: true\n---\nProject skill body.\n`,
    ),
    writeFile(
      path.join(skillRoot, "nested", "SKILL.md"),
      `---\ndescription: Nested fixture skill\n---\nNested skill body.\n`,
    ),
    writeFile(
      path.join(root, ".claude", "skills", "claude-skill", "SKILL.md"),
      `---\nname: Claude Skill\ndescription: Claude fixture skill\n---\nClaude skill body.\n`,
    ),
    writeFile(
      path.join(root, ".agents", "skills", "agents-skill", "SKILL.md"),
      `---\nname: Agents Skill\ndescription: Agents fixture skill\n---\nAgents skill body.\n`,
    ),
  ])
  // The global config's `../global-extra` resolves against HOME (root in this fixture).
  await writeFile(
    path.join(root, "global-extra", "SKILL.md").replace("/SKILL.md", "/placeholder"),
    "",
  ).catch(() => undefined)
  await mkdir(path.join(root, "global-extra"), { recursive: true })
  await writeFile(
    path.join(root, "global-extra", "SKILL.md"),
    `---\nname: Global Extra\ndescription: Extra fixture skill\n---\nExtra skill body.\n`,
  )

  const auth = `opencode:${password}`
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const sample = async (name: string, route: string, authorized = true, directory?: string) => {
    const url = new URL(route, origin)
    if (directory !== undefined) url.searchParams.set("location[directory]", directory)
    const reply = await info(url, authorized ? auth : undefined)
    const body = reply.body === "" ? null : JSON.parse(reply.body)
    records.push({ name, ...reply, body })
    return { reply, body }
  }
  const data = (body: unknown) => (body as { data?: unknown }).data
  const names = (body: unknown, key: string) => {
    const value = data(body) as Record<string, unknown>[] | undefined
    return (Array.isArray(value) ? value : []).map((item) => item[key])
  }

  // Location catalogs settle asynchronously in TS (the first read is a cold empty snapshot).
  // Poll briefly until the built-in agents appear instead of asserting the racy first read.
  const settledList = async (name: string, route: string, key: string, required: string[]) => {
    let reply = await sample(`${name} poll`, route, true, workspace)
    for (let attempt = 0; attempt < 40; attempt++) {
      const ids = names(reply.body, key)
      if (required.every((item) => ids.includes(item))) break
      await Bun.sleep(100)
      reply = await sample(`${name} poll`, route, true, workspace)
    }
    records[records.length - 1]!.name = name
    return reply
  }
  const agents = await settledList("agent list", "/api/agent", "id", ["build", "reviewer", "fixture-global", "fixture-project"])
  assert.equal(agents.reply.status, 200, JSON.stringify(agents.body))
  assert.ok(names(agents.body, "id").includes("build"), "build agent missing")
  assert.ok(names(agents.body, "id").includes("reviewer"), "configured reviewer missing")
  assert.ok(names(agents.body, "id").includes("fixture-global"), "global markdown agent missing")
  assert.ok(names(agents.body, "id").includes("fixture-project"), "project markdown agent missing")

  const agent = await sample("agent get build", "/api/agent/build", true, workspace)
  assert.equal(agent.reply.status, 200, JSON.stringify(agent.body))
  assert.equal((data(agent.body) as { id: string }).id, "build")
  const missingAgent = await sample("agent get missing", "/api/agent/missing-fixture", true, workspace)
  assert.equal(missingAgent.reply.status, 404, JSON.stringify(missingAgent.body))

  const commands = await settledList("command list", "/api/command", "name", ["init", "review", "ship", "deploy", "audit"])
  assert.equal(commands.reply.status, 200, JSON.stringify(commands.body))
  for (const expected of ["init", "review", "ship", "deploy", "audit"]) {
    assert.ok(names(commands.body, "name").includes(expected), `${expected} command missing`)
  }

  const skills = await settledList("skill list", "/api/skill", "id", ["global-skill", "project-skill", "nested", "claude-skill", "agents-skill"])
  assert.equal(skills.reply.status, 200, JSON.stringify(skills.body))
  for (const expected of ["global-skill", "project-skill", "nested", "claude-skill", "agents-skill"]) {
    assert.ok(names(skills.body, "id").includes(expected), `${expected} skill missing`)
  }

  const references = await settledList("reference list", "/api/reference", "name", ["docs", "remote", "hidden"])
  assert.equal(references.reply.status, 200, JSON.stringify(references.body))
  for (const expected of ["docs", "remote", "hidden"]) {
    assert.ok(names(references.body, "name").includes(expected), `${expected} reference missing`)
  }

  const providers = await settledList("provider list", "/api/provider", "id", ["fixture-provider"])
  assert.equal(providers.reply.status, 200, JSON.stringify(providers.body))
  assert.ok(names(providers.body, "id").includes("fixture-provider"), "fixture provider missing")
  const provider = await sample("provider get fixture", "/api/provider/fixture-provider", true, workspace)
  assert.equal(provider.reply.status, 200, JSON.stringify(provider.body))
  const missingProvider = await sample("provider get missing", "/api/provider/missing-fixture", true, workspace)
  assert.equal(missingProvider.reply.status, 404, JSON.stringify(missingProvider.body))

  const models = await settledList("model list", "/api/model", "id", ["fixture-model"])
  assert.equal(models.reply.status, 200, JSON.stringify(models.body))
  assert.ok(names(models.body, "id").includes("fixture-model"), "fixture model missing")
  const defaultModel = await sample("model default", "/api/model/default", true, workspace)
  assert.equal(defaultModel.reply.status, 200, JSON.stringify(defaultModel.body))
  assert.equal((data(defaultModel.body) as { id: string }).id, "fixture-model")

  await sample("agent missing location", "/api/agent", true, path.join(root, "missing"))
  await sample("agent unauthorized", "/api/agent", false, workspace)
  await sample("model unauthorized", "/api/model", false, workspace)
  return records
}

async function recordStartup(origin: string, root: string, password: string, env: typeof gitEnv) {
  const globalConfig = path.join(root, "config", "opencode")
  const plain = path.join(root, "plain project")
  const main = path.join(root, "main checkout")
  const feature = path.join(root, "feature checkout")
  const empty = path.join(root, "empty repo")
  const detached = path.join(root, "detached checkout")
  const commitEnv = {
    ...env,
    GIT_AUTHOR_NAME: "Fixture",
    GIT_AUTHOR_EMAIL: "fixture@example.invalid",
    GIT_AUTHOR_DATE: "2025-01-01T00:00:00Z",
    GIT_COMMITTER_NAME: "Fixture",
    GIT_COMMITTER_EMAIL: "fixture@example.invalid",
    GIT_COMMITTER_DATE: "2025-01-01T00:00:00Z",
  }
  function git(...args: string[]) {
    const result = Bun.spawnSync(["git", ...args], { cwd: root, env: commitEnv })
    assert.equal(result.exitCode, 0, result.stderr.toString())
    return result.stdout.toString().trim()
  }
  for (const repo of [main, empty]) {
    git("init", "--quiet", "--template=", "--initial-branch=main", "--object-format=sha1", repo)
  }
  git("-C", main, "commit", "--quiet", "--allow-empty", "-m", "Fixture root")
  const commit = git("-C", main, "rev-parse", "HEAD")
  git("-C", main, "worktree", "add", "--quiet", "-b", "feature", feature, "HEAD")
  git("-C", main, "worktree", "add", "--quiet", "--detach", detached, "HEAD")
  await Promise.all([
    mkdir(plain, { recursive: true }),
    mkdir(path.join(main, "nested"), { recursive: true }),
    mkdir(path.join(feature, "nested"), { recursive: true }),
    mkdir(path.join(main, ".opencode"), { recursive: true }),
    mkdir(globalConfig, { recursive: true }),
    writeFile(path.join(globalConfig, "opencode.json"), `${JSON.stringify({ shell: "/bin/global-shell", username: "global-user" })}\n`),
    writeFile(
      path.join(main, ".opencode", "opencode.jsonc"),
      `{\n  // fixture project config\n  "shell": "/bin/project-shell",\n  "default_agent": "build",\n}\n`,
    ),
    writeFile(path.join(plain, "opencode.json"), `${JSON.stringify({ username: "plain-user" })}\n`),
  ])
  const auth = `opencode:${password}`
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const sample = async (name: string, route: string, authorized = true, directory?: string) => {
    const url = new URL(route, origin)
    if (directory !== undefined) url.searchParams.set("location[directory]", directory)
    const reply = await info(url, authorized ? auth : undefined)
    const body = reply.body === "" ? null : JSON.parse(reply.body)
    records.push({ name, ...reply, body })
    return body
  }
  const normalizeTimes = (value: unknown): unknown =>
    JSON.parse(
      JSON.stringify(value, (key, item) => {
        if (["created", "updated", "active"].includes(key) && Number.isSafeInteger(item)) return "$TIME"
        if (key === "id" && typeof item === "string" && /^[0-9a-f]{40}$/.test(item) && item !== commit) return "$ID"
        return item
      }),
    )

  assert.deepEqual((await sample("vcs plain", "/api/vcs", true, plain)).data, { branch: {} })
  // TS refreshes branch info from a forked reconcile after location boot, so poll briefly
  // instead of asserting a racy first read.
  const settled = async (directory: string) => {
    for (let attempt = 0; attempt < 40; attempt++) {
      const data = (await sample("poll", "/api/vcs", true, directory)).data
      if (data?.provider === "git") return data
      await Bun.sleep(100)
    }
    return (await sample("poll", "/api/vcs", true, directory)).data
  }
  assert.deepEqual(await settled(main), { provider: "git", branch: { current: "main", default: "main" } })
  assert.deepEqual(await settled(path.join(main, "nested")), {
    provider: "git",
    branch: { current: "main", default: "main" },
  })
  assert.deepEqual(await settled(feature), { provider: "git", branch: { current: "feature", default: "main" } })
  assert.deepEqual(await settled(detached), { provider: "git", branch: { default: "main" } })
  assert.deepEqual(await settled(empty), { provider: "git", branch: { current: "main" } })
  assert.equal((await sample("vcs missing", "/api/vcs", true, path.join(root, "missing"))).message, `Location not found: ${path.join(root, "missing")}`)
  await sample("vcs unauthorized", "/api/vcs", false, main)

  const projects = (await sample("project list", "/api/project")) as { id: string; canonical: string }[]
  assert.ok(Array.isArray(projects), "project list must be an array")
  for (const project of projects) {
    assert.equal(typeof project.id, "string")
    assert.equal(typeof project.canonical, "string")
    assert.ok(Array.isArray((project as unknown as { sandboxes: unknown }).sandboxes))
    assert.ok("time" in project && typeof (project as unknown as { time: { created: unknown } }).time.created === "number")
  }
  records[records.length - 1]!.body = normalizeTimes(projects)
  await sample("project list archived flag", "/api/project?archived=true")
  records[records.length - 1]!.body = normalizeTimes(records[records.length - 1]!.body)
  await sample("project list unauthorized", "/api/project", false)

  const entries = (await sample("config main", "/api/config", true, main)) as { type: string; path?: string; info?: Record<string, unknown> }[]
  assert.ok(Array.isArray(entries), "config entries must be an array")
  assert.ok(entries.some((entry) => entry.type === "document" && entry.path?.endsWith(`${path.sep}opencode.json`)), "global document missing")
  assert.ok(entries.some((entry) => entry.type === "document" && entry.path?.endsWith(`${path.sep}.opencode${path.sep}opencode.jsonc`)), "project document missing")
  assert.ok(entries.some((entry) => entry.type === "directory"), "directory marker missing")
  assert.ok(entries.some((entry) => entry.type === "document" && entry.info?.shell === "/bin/fixture-shell"), "content document missing")
  await sample("config plain", "/api/config", true, plain)
  await sample("config missing", "/api/config", true, path.join(root, "missing"))
  await sample("config unauthorized", "/api/config", false, main)
  return records
}

async function recordEvents(origin: string, password: string) {
  const url = new URL("/api/event", origin)
  const auth = `opencode:${password}`
  const rejected = await info(url)
  url.searchParams.set("types", "not-a-server-event")
  const invalid = await info(url, auth)
  url.search = ""

  const first = await readEventStart(url, auth)
  first.response.destroy()
  await first.closed

  url.searchParams.append("types", "session.created")
  url.searchParams.append("types", "rpc.fixture")
  const second = await readEventStart(url, auth)
  assert.notEqual(first.eventID, second.eventID, "reconnect must generate a new event ID")
  assert.notEqual(first.streamID, second.streamID, "reconnect must generate a new stream ID")
  return {
    response: second.response,
    records: [
      { name: "unauthorized", ...rejected, body: JSON.parse(rejected.body) },
      { name: "invalid event type", ...invalid, body: JSON.parse(invalid.body) },
      { name: "unfiltered subscription", ...first.record },
      { name: "reconnect with repeated type filters", ...second.record },
    ],
  }
}

async function readEventStart(url: URL, auth: string) {
  const response = await new Promise<IncomingMessage>((resolve, reject) => {
    request(
      url,
      { agent: false, auth, headers: { accept: "text/event-stream" }, signal: AbortSignal.timeout(15_000) },
      resolve,
    )
      .once("error", reject)
      .end()
  })
  assert.equal(response.statusCode, 200, `${url.pathname}${url.search}`)
  const closed = new Promise<void>((resolve) => response.once("close", resolve))
  const frames = await new Promise<{ event: string; comment: string }>((resolve, reject) => {
    let buffer = ""
    let event: string | undefined
    let comment: string | undefined
    function read(chunk: string) {
      buffer += chunk
      for (let end = buffer.indexOf("\n\n"); end !== -1; end = buffer.indexOf("\n\n")) {
        const frame = buffer.slice(0, end + 2)
        buffer = buffer.slice(end + 2)
        if (frame.startsWith(":")) comment ??= frame
        if (frame.startsWith("data: ")) event ??= frame
        // A concurrent heartbeat is not a data event; it can arrive before or after the handshake.
        if (event !== undefined && comment !== undefined) {
          response.off("data", read)
          resolve({ event, comment })
          return
        }
      }
    }
    response.once("error", reject)
    response.once("close", () => reject(new Error("Event stream closed before startup frames arrived")))
    response.setEncoding("utf8").on("data", read)
  })
  const connected = JSON.parse(frames.event.slice("data: ".length))
  assert.equal(connected.type, "server.connected")
  assert.match(connected.id, /^evt_[0-9a-f]{12}[0-9A-Za-z]{14}$/)
  assert.match(connected.data.stream, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
  return {
    response,
    closed,
    eventID: connected.id as string,
    streamID: connected.data.stream as string,
    record: {
      status: response.statusCode,
      headers: {
        "content-type": response.headers["content-type"],
        "cache-control": response.headers["cache-control"],
        "x-accel-buffering": response.headers["x-accel-buffering"],
        "x-content-type-options": response.headers["x-content-type-options"],
      },
      event: frames.event.replace(connected.id, "$EVENT_ID").replace(connected.data.stream, "$STREAM_ID"),
      heartbeat: frames.comment,
    },
  }
}

function gatedModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const answer = "Fixture model finished."
  const started = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          started.resolve()
          await release.promise
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant" }, finish_reason: null }] },
            { choices: [{ index: 0, delta: { content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 10, completion_tokens: 1, total_tokens: 11 } },
          ]
          return new Response(
            `${chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join("")}data: [DONE]\n\n`,
            {
              headers: { "content-type": "text/event-stream" },
            },
          )
        },
      },
    },
  })
  return {
    model,
    answer,
    started: started.promise,
    release: release.resolve,
    close() {
      release.resolve()
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"] },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

function titleModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const altModel = { providerID: "session-fixture", id: "fixture-alt-model" }
  const title = "Fixture generated title"
  const altTitle = "Fixture alt generated title"
  const seenModels: string[] = []
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.ok(input.model === model.id || input.model === altModel.id, `unexpected model ${input.model}`)
          seenModels.push(String(input.model))
          calls += 1
          const content = input.model === altModel.id ? altTitle : title
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant" }, finish_reason: null }] },
            { choices: [{ index: 0, delta: { content }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 10, completion_tokens: 2, total_tokens: 12 } },
          ]
          return new Response(
            `${chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join("")}data: [DONE]\n\n`,
            { headers: { "content-type": "text/event-stream" } },
          )
        },
      },
    },
  })
  return {
    model,
    altModel,
    title,
    altTitle,
    seenModels,
    get calls() {
      return calls
    },
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"] },
              limit: { context: 32_000, output: 2_000 },
            },
            [altModel.id]: {
              name: "Fixture alt model",
              capabilities: { input: ["text"], output: ["text"] },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionTitle(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof titleModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const titleOf = (data: unknown) => (data as { title?: string } | undefined)?.title ?? null

  // Session with no messages: regeneration is a no-op (still 204).
  const emptyId = "ses_title_empty"
  await api("/api/session", "POST", {
    id: emptyId,
    title: "Empty title fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const beforeEmpty = await api(`/api/session/${emptyId}`)
  const regenEmpty = await exchange(`/api/session/${emptyId}`, "PATCH", { title: "" })
  records.push({ name: "title regen empty title on empty session", status: regenEmpty.status, body: { before: titleOf(beforeEmpty), after: titleOf(await api(`/api/session/${emptyId}`)) } })

  // Session with one user message: empty title regenerates from it.
  const id = "ses_title_fixture"
  await api("/api/session", "POST", {
    id,
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_title_first", text: "Debug the production 500 errors please." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const before = await api(`/api/session/${id}`)
  const regen = await exchange(`/api/session/${id}`, "PATCH", { title: "" })
  const after = await api(`/api/session/${id}`)
  records.push({
    name: "title regen from first message",
    status: regen.status,
    body: {
      beforeIsFallbackOrNull: typeof titleOf(before) === "string" || titleOf(before) === null,
      after: titleOf(after),
      modelCallsAtLeast2: fixture.calls >= 2,
    },
  })
  // Regenerating again with the same model answer keeps the title (no change, still 204).
  const regen2 = await exchange(`/api/session/${id}`, "PATCH", { title: "" })
  records.push({ name: "title regen again same answer", status: regen2.status, body: { after: titleOf(await api(`/api/session/${id}`)) } })

  // No session model and no title-agent model: TS falls back to the
  // session's last assistant model (`store.lastModel`) before the
  // global default. Run one step on the alt model, then switch the
  // session model off so only lastModel can pick it.
  const lastId = "ses_title_lastmodel"
  await api("/api/session", "POST", {
    id: lastId,
    agent: "build",
    location: { directory: root },
    model: fixture.altModel,
  })
  await api(`/api/session/${lastId}/prompt`, "POST", { id: "msg_title_last_first", text: "Summarize the outage timeline please." })
  await api(`/api/experimental/session/${lastId}/wait`, "POST")
  const cleared = await exchange(`/api/session/${lastId}`, "PATCH", { model: null })
  await api(`/api/session/${lastId}/prompt`, "POST", { id: "msg_title_last_second", text: "And the follow-up steps taken." })
  await api(`/api/experimental/session/${lastId}/wait`, "POST")
  const seenBefore = [...fixture.seenModels]
  const regenLast = await exchange(`/api/session/${lastId}`, "PATCH", { title: "" })
  const afterLast = await api(`/api/session/${lastId}`)
  records.push({
    name: "title regen falls back to last model",
    status: regenLast.status,
    body: {
      clearedStatus: cleared.status,
      after: titleOf(afterLast),
      titleModels: fixture.seenModels.slice(seenBefore.length),
    },
  })
  return records
}

function machineToolsModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const script = [
    { name: "read", args: JSON.stringify({ path: "filebox:/home/worker/a.txt" }) },
    { name: "write", args: JSON.stringify({ path: "filebox:/home/worker/big.bin", content: "x".repeat(150 * 1024) }) },
    { name: "edit", args: JSON.stringify({ path: "filebox:/home/worker/a.txt", oldString: "hello machine", newString: "hello paired machine" }) },
  ]
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          const step = script[calls]
          calls += 1
          if (step) {
            const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
            const useExecute = advertised.includes("execute") && !advertised.includes(step.name)
            const callName = useExecute ? "execute" : step.name
            const callArgs = useExecute
              ? JSON.stringify({ code: `return await tools.${step.name}(${step.args})` })
              : step.args
            const chunks = [
              { id: "chatcmpl-mt", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: `call_mt_${calls}`, type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-mt", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-mt", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 10, completion_tokens: 2, total_tokens: 12 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, {
              headers: { "content-type": "text/event-stream" },
            })
          }
          const answer = "Machine tools done."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 10, completion_tokens: 2, total_tokens: 12 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, {
            headers: { "content-type": "text/event-stream" },
          })
        },
      },
    },
  })
  return {
    model,
    get calls() {
      return calls
    },
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionMachineTools(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof machineToolsModel>,
) {
  const crypto = await import("node:crypto")
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const wsBase = origin.replace(/^http/, "ws")
  const PROLOGUE = new TextEncoder().encode("opencode-link-v1")
  const HOME = new TextEncoder().encode("opencode-link-v1/home:")
  const MACHINE = new TextEncoder().encode("opencode-link-v1/machine:")
  const concat = (...parts: Uint8Array[]) => {
    const out = new Uint8Array(parts.reduce((n, part) => n + part.byteLength, 0))
    let offset = 0
    for (const part of parts) { out.set(part, offset); offset += part.byteLength }
    return out
  }
  const sha256 = (data: Uint8Array) => new Uint8Array(crypto.createHash("sha256").update(data).digest())
  const hmac = (key: Uint8Array, data: Uint8Array) => new Uint8Array(crypto.createHmac("sha256", key).update(data).digest())
  const hkdf2 = (ck: Uint8Array, ikm: Uint8Array) => {
    const temp = hmac(ck, ikm)
    const out1 = hmac(temp, Uint8Array.of(1))
    return [out1, hmac(temp, concat(out1, Uint8Array.of(2)))] as const
  }
  const nonce12 = (n: number) => { const nonce = Buffer.alloc(12); nonce.writeBigUInt64BE(BigInt(n), 4); return nonce }
  class Cipher {
    key: Uint8Array | undefined
    n = 0
    constructor(key?: Uint8Array) { this.key = key }
    encrypt(ad: Uint8Array, plaintext: Uint8Array) {
      if (!this.key) return new Uint8Array(plaintext)
      const cipher = crypto.createCipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) cipher.setAAD(Buffer.from(ad))
      this.n += 1
      return concat(cipher.update(plaintext), cipher.final(), cipher.getAuthTag())
    }
    decrypt(ad: Uint8Array, ciphertext: Uint8Array) {
      if (!this.key) return new Uint8Array(ciphertext)
      const decipher = crypto.createDecipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) decipher.setAAD(Buffer.from(ad))
      decipher.setAuthTag(Buffer.from(ciphertext.subarray(ciphertext.byteLength - 16)))
      this.n += 1
      return concat(decipher.update(ciphertext.subarray(0, ciphertext.byteLength - 16)), decipher.final())
    }
  }
  const x25519 = () => {
    const seed = crypto.randomBytes(32)
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(mine).export({ format: "der", type: "spki" })).subarray(12)), privateKey: Buffer.from(seed) }
  }
  const dh = (priv: Buffer, peerPub: Uint8Array) => {
    const peer = crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b656e032100", "hex"), peerPub]), format: "der", type: "spki" })
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), priv]), format: "der", type: "pkcs8" })
    return new Uint8Array(crypto.diffieHellman({ privateKey: mine, publicKey: peer }))
  }
  const edFromSeed = (seed: Uint8Array) => {
    const pk = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(pk).export({ format: "der", type: "spki" })).subarray(12)), sign: (b: Uint8Array) => new Uint8Array(crypto.sign(null, b, pk)) }
  }
  const edVerify = (pub: Uint8Array, bytes: Uint8Array, sig: Uint8Array) =>
    crypto.verify(null, bytes, crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pub]), format: "der", type: "spki" }), sig)
  const packMux = (kind: number, flags: number, channelID: number, payload: Uint8Array) => {
    const out = new Uint8Array(5 + payload.byteLength)
    out[0] = ((kind & 0x0f) << 4) | (flags & 0x0f)
    new DataView(out.buffer).setUint32(1, channelID, false)
    out.set(payload, 5)
    return out
  }
  const unpackMux = (plain: Uint8Array) => ({
    kind: plain[0] >> 4,
    flags: plain[0] & 0x0f,
    channelID: new DataView(plain.buffer, plain.byteOffset, 5).getUint32(1, false),
    payload: plain.subarray(5),
  })

  const files = new Map<string, Uint8Array>([["/home/worker/a.txt", new TextEncoder().encode("hello machine")]])
  const infoOf = (path: string) => {
    const bytes = files.get(path)
    return bytes === undefined ? null : { type: "file", size: bytes.byteLength, mtimeMs: 1700000000000 }
  }
  let bulkWrites = 0

  const added = await exchange("/api/experimental/machine", "POST", { name: "filebox", reach: [] })
  const invite = added.body?.data as { join: string } | undefined
  assert.ok(invite?.join, `add must return a join string: ${JSON.stringify(added)}`)
  const joinWire = JSON.parse(Buffer.from(invite.join.slice("ocjoin_".length), "base64url").toString())
  const homeKey = new Uint8Array(Buffer.from(joinWire.home, "base64url"))
  const joinSecret = new Uint8Array(Buffer.from(joinWire.secret, "base64url"))
  const worker = edFromSeed(Buffer.alloc(32, 19))

  const socket = new WebSocket(`${wsBase}/api/experimental/machine/link`)
  socket.binaryType = "arraybuffer"
  const incoming: Uint8Array[] = []
  let incomingWaiter: ((v: Uint8Array) => void) | null = null
  socket.addEventListener("message", (e) => {
    const bytes = new Uint8Array(e.data as ArrayBuffer)
    if (incomingWaiter) { const w = incomingWaiter; incomingWaiter = null; w(bytes) }
    else incoming.push(bytes)
  })
  const name = new TextEncoder().encode("Noise_XX_25519_AESGCM_SHA256")
  let h = new Uint8Array(32); h.set(name)
  let ck = new Uint8Array(h)
  let cipher = new Cipher()
  const le = x25519(), ls = x25519()
  const mixHash = (d: Uint8Array) => { h = sha256(concat(h, d)) }
  const mixKey = (ikm: Uint8Array) => { const [nck, t] = hkdf2(ck, ikm); ck = nck; cipher = new Cipher(t) }
  const encH = (pt: Uint8Array) => { const ct = cipher.encrypt(h, pt); mixHash(ct); return ct }
  const decH = (ct: Uint8Array) => { const pt = cipher.decrypt(h, ct); mixHash(ct); return pt }
  mixHash(PROLOGUE)
  const nextMessage = () =>
    new Promise<Uint8Array>((resolve, reject) => {
      const queued = incoming.shift()
      if (queued) return resolve(queued)
      const timer = setTimeout(() => reject(new Error("timeout")), 20_000)
      incomingWaiter = (bytes) => { clearTimeout(timer); resolve(bytes) }
      socket.addEventListener("close", () => { clearTimeout(timer); reject(new Error("closed")) }, { once: true })
    })
  await new Promise<void>((resolve, reject) => { socket.addEventListener("open", () => resolve(), { once: true }); socket.addEventListener("error", () => reject(new Error("open failed")), { once: true }) })
  mixHash(le.publicKey)
  encH(new Uint8Array(0))
  const h1 = new Uint8Array(h)
  socket.send(le.publicKey)
  const msg2 = await nextMessage()
  const re = msg2.subarray(0, 32); mixHash(re)
  mixKey(dh(le.privateKey, re))
  const rs = decH(msg2.subarray(32, 80))
  mixKey(dh(le.privateKey, rs))
  const payload2 = decH(msg2.subarray(80))
  assert.ok(payload2.subarray(0, 32).every((b, i) => b === homeKey[i]) && edVerify(homeKey, concat(HOME, rs, h1), payload2.subarray(32)), "home proof")
  const sig3 = worker.sign(concat(MACHINE, ls.publicKey, h))
  const encS = encH(ls.publicKey)
  mixKey(dh(ls.privateKey, re))
  socket.send(concat(encS, encH(concat(worker.publicKey, sig3, Uint8Array.of(1), joinSecret))))
  const [sendK, recvK] = hkdf2(ck, new Uint8Array(0))
  const sendC = new Cipher(sendK), recvC = new Cipher(recvK)
  const sendMux = (kind: number, flags: number, channelID: number, payload: Uint8Array) =>
    socket.send(sendC.encrypt(new Uint8Array(0), packMux(kind, flags, channelID, payload)))
  const welcomeMsg = await nextMessage()
  const welcome = new TextDecoder().decode(recvC.decrypt(new Uint8Array(0), welcomeMsg))
  records.push({ name: "mt welcome", status: 200, body: { welcome } })
  const hello = JSON.stringify({ type: "hello", protocol: 4, os: "linux", arch: "x64", home: "/home/worker", instance: "inst-mt-1", processes: [], version: "0.1.0" })
  socket.send(sendC.encrypt(new Uint8Array(0), concat(Uint8Array.of(0), new TextEncoder().encode(hello))))
  const firstPlain = recvC.decrypt(new Uint8Array(0), await nextMessage())
  records.push({ name: "mt settings first", status: 200, body: { kind: unpackMux(firstPlain).kind } })
  const workerSettings = JSON.stringify({ version: 1, controlCredit: 524288, maxBulkPayload: 65514, channels: ["bulk-read", "bulk-write"] })
  sendMux(1, 0, 0, new TextEncoder().encode(workerSettings))

  const loop = (async () => {
    let assembled = new Uint8Array(0)
    const bulkInbound = new Map<number, Uint8Array[]>()
    for (;;) {
      let message: Uint8Array
      try { message = await nextMessage() } catch { return }
      const plain = recvC.decrypt(new Uint8Array(0), message)
      const frame = unpackMux(plain)
      if (frame.kind === 2) {
        const open = JSON.parse(new TextDecoder().decode(frame.payload)) as { kind: string; path: string; mode?: string; initialCredit: number }
        if (open.kind === "bulk-read") {
          const bytes = files.get(open.path)
          if (bytes === undefined) {
            sendMux(3, 0, frame.channelID, new TextEncoder().encode(JSON.stringify({ ok: false, code: 4, message: "missing", fsError: { kind: "not_found", message: "missing" } })))
            continue
          }
          sendMux(3, 0, frame.channelID, new TextEncoder().encode(JSON.stringify({ ok: true, initialCredit: open.initialCredit, info: infoOf(open.path) })))
          let credit = open.initialCredit
          let sent = 0
          while (sent < bytes.byteLength && credit > 0) {
            const take = Math.min(65514, bytes.byteLength - sent, credit)
            sendMux(4, 0, frame.channelID, bytes.subarray(sent, sent + take))
            sent += take
            credit -= take
          }
          if (sent >= bytes.byteLength) sendMux(4, 1, frame.channelID, new Uint8Array(0))
          continue
        }
        if (open.kind === "bulk-write") {
          bulkWrites += 1
          bulkInbound.set(frame.channelID, [])
          sendMux(3, 0, frame.channelID, new TextEncoder().encode(JSON.stringify({ ok: true, initialCredit: open.initialCredit })))
          continue
        }
        continue
      }
      if (frame.kind === 5) continue
      if (frame.kind === 6) { bulkInbound.delete(frame.channelID); continue }
      if (frame.kind === 4 && frame.channelID !== 1) {
        const parts = bulkInbound.get(frame.channelID)
        if (!parts) continue
        if (frame.payload.byteLength > 0) parts.push(new Uint8Array(frame.payload))
        // Grant more window per chunk (already-accumulated credit model is
        // fingerprinted only by completion; probe payloads fit turns).
        sendMux(5, 0, frame.channelID, new Uint8Array([0, 1, 0, 0]))
        if (frame.flags & 1) {
          const data = concat(...parts)
          bulkInbound.delete(frame.channelID)
          const name = frame.channelID
          void name
          // Recover the path from the last OPEN: the only bulk-write target in this probe.
          files.set("/home/worker/big.bin", data)
          const outcome = JSON.stringify({ ok: true })
          sendMux(4, 3, frame.channelID, new TextEncoder().encode(outcome))
        }
        continue
      }
      if (frame.kind !== 4 || frame.channelID !== 1) continue
      assembled = concat(assembled, frame.payload)
      if ((frame.flags & 2) === 0) continue
      const text = new TextDecoder().decode(assembled)
      assembled = new Uint8Array(0)
      const value = JSON.parse(text) as { type?: string; req?: number; call?: string; path?: string; range?: { offset: number; length: number }; bytes?: string }
      if (value.type !== "fs" || typeof value.req !== "number" || typeof value.call !== "string" || typeof value.path !== "string") continue
      const reply = (payload: unknown) => sendMux(4, 2, 1, new TextEncoder().encode(JSON.stringify({ type: "fs", req: value.req, ...payload as object })))
      if (value.call === "stat") {
        const info = infoOf(value.path)
        if (info === null) reply({ ok: false, error: { kind: "not_found", message: "missing" } })
        else reply({ ok: true, result: info })
      } else if (value.call === "read") {
        const bytes = files.get(value.path)
        if (bytes === undefined) { reply({ ok: false, error: { kind: "not_found", message: "missing" } }); continue }
        const offset = value.range?.offset ?? 0
        const length = value.range?.length ?? bytes.byteLength
        const slice = bytes.subarray(offset, Math.min(bytes.byteLength, offset + length))
        reply({ ok: true, result: { info: infoOf(value.path), bytes: Buffer.from(slice).toString("base64") } })
      } else if (value.call === "write") {
        const data = Buffer.from(value.bytes ?? "", "base64")
        files.set(value.path, new Uint8Array(data))
        reply({ ok: true, result: null })
      } else if (value.call === "list") {
        const prefix = value.path.endsWith("/") ? value.path : `${value.path}/`
        const entries = [...files.keys()].filter((p) => p.startsWith(prefix) && !p.slice(prefix.length).includes("/")).map((p) => ({ name: p.slice(prefix.length), type: "file" }))
        reply({ ok: true, result: entries })
      }
    }
  })()
  void loop

  const id = "ses_machine_tools"
  await api("/api/session", "POST", {
    id,
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_mt_first", text: "Use the machine tools." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  const summarized = (needle: string) => flat.includes(needle)
  const bigState = files.get("/home/worker/big.bin")
  records.push({
    name: "machine tools session outcome",
    status: 200,
    body: {
      readOk: summarized("hello machine"),
      editedOk: summarized("hello paired machine") || files.get("/home/worker/a.txt") !== undefined && new TextDecoder().decode(files.get("/home/worker/a.txt")!).includes("paired"),
      bigWritten: bigState !== undefined && bigState.byteLength === 150 * 1024 && bigState.every((b) => b === 0x78),
      bulkWriteChannels: bulkWrites,
      modelCalls: fixture.calls,
    },
  })
  socket.close()
  return records
}

function toolsModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const readText = "hello tools"
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "read"
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: 'return await tools.read({ path: "fixture.txt" })' })
            : JSON.stringify({ path: "fixture.txt" })
          if (calls === 1) {
            const chunks = [
              {
                id: "chatcmpl-fixture",
                choices: [
                  {
                    index: 0,
                    delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_read", type: "function", function: { name: callName, arguments: "" } }] },
                    finish_reason: null,
                  },
                ],
              },
              {
                id: "chatcmpl-fixture",
                choices: [
                  {
                    index: 0,
                    delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] },
                    finish_reason: null,
                  },
                ],
              },
              {
                id: "chatcmpl-fixture",
                choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }],
                usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 },
              },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, {
              headers: { "content-type": "text/event-stream" },
            })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes(readText), `continuation must carry the tool result, got: ${content}`)
          const answer = "Tool result received."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, {
            headers: { "content-type": "text/event-stream" },
          })
        },
      },
    },
  })
  return {
    model,
    answer: "Tool result received.",
    echoText: readText,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionEvents(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_events_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session events fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")

  const auth = `opencode:${password}`
  const collected: string[] = []
  let sawConnected = false
  const response = await new Promise<IncomingMessage>((resolve, reject) => {
    request(new URL("/api/event", origin), { agent: false, auth, headers: { accept: "text/event-stream" }, signal: AbortSignal.timeout(20_000) }, resolve)
      .once("error", reject)
      .end()
  })
  assert.equal(response.statusCode, 200)
  response.setEncoding("utf8")
  let buffer = ""
  const done = new Promise<void>((resolve) => {
    response.on("data", (chunk: string) => {
      buffer += chunk
      for (let end = buffer.indexOf("\n\n"); end !== -1; end = buffer.indexOf("\n\n")) {
        const frame = buffer.slice(0, end + 2)
        buffer = buffer.slice(end + 2)
        if (!frame.startsWith("data: ")) continue
        try {
          const event = JSON.parse(frame.slice("data: ".length)) as { type?: string }
          if (event.type === "server.connected") sawConnected = true
          else if (typeof event.type === "string" && event.type.startsWith("session.")) collected.push(event.type)
        } catch {}
      }
      if (collected.includes("session.step.ended") && collected.length >= 5) resolve()
    })
    response.once("close", resolve)
    setTimeout(resolve, 15_000)
  })
  await new Promise((r) => setTimeout(r, 300))
  await api(`/api/session/${id}/prompt`, "POST", { text: "Use the tool to read the file." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  await done
  response.destroy()
  assert.ok(sawConnected, "server.connected missing")
  const has = (t: string) => collected.includes(t)
  assert.ok(has("session.step.started"), `step.started missing: ${collected.join(",")}`)
  assert.ok(has("session.tool.called"), `tool.called missing: ${collected.join(",")}`)
  assert.ok(has("session.step.ended"), `step.ended missing: ${collected.join(",")}`)
  records.push({
    name: "session events",
    status: 200,
    body: {
      sawConnected,
      types: collected,
      hasStarted: has("session.step.started"),
      hasToolCalled: has("session.tool.called"),
      hasStepEnded: has("session.step.ended"),
    },
  })
  return records
}

function shellModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const marker = "shell-marker-42"
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") && !advertised.includes("shell") ? "execute" : "shell"
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return await tools.shell({ command: "printf shell-marker-42" })` })
            : JSON.stringify({ command: "printf shell-marker-42" })
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_shell", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes(marker), `continuation must carry shell output, got: ${content}`)
          const answer = "Shell output received."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Shell output received.",
    marker,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

/** Model that starts a background shell, then answers on any continuation. */
function shellBackgroundModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") && !advertised.includes("shell") ? "execute" : "shell"
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return await tools.shell({ command: "printf bg-marker; sleep 1", background: true })` })
            : JSON.stringify({ command: "printf bg-marker; sleep 1", background: true })
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_shell_bg", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const answer = "Background started."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Background started.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

/** Model that spawns a general subagent (direct in Rust, via Code Mode in TS when advertised). */
function subagentModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          // In TS the subagent tool is codemode:false (direct); fall back to execute if needed.
          const direct = advertised.includes("subagent")
          const callName = direct ? "subagent" : "execute"
          const argsDirect = { agent: "general", description: "Say hello", prompt: "Say hello to the child." }
          const callArgs = direct
            ? JSON.stringify(argsDirect)
            : JSON.stringify({ code: `return await tools.subagent(${JSON.stringify(argsDirect)})` })
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const alreadyCalled = calls > 1 && toolMessage !== undefined
          if (!alreadyCalled) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_sub", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const answer = "Subagent started."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Subagent started.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionSubagent(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof subagentModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_subagent_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session subagent fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const controller = new AbortController()
  const eventTypes: string[] = []
  const progressMetadatas: unknown[] = []
  const eventsPromise = (async () => {
    try {
      const res = await fetch(new URL("/api/event", origin), {
        headers: { authorization: `Basic ${btoa(`opencode:${password}`)}` },
        signal: controller.signal,
      })
      const reader = res.body!.getReader()
      const decoder = new TextDecoder()
      for (;;) {
        const { done, value } = await reader.read()
        if (done) break
        for (const line of decoder.decode(value).split("\n")) {
          if (!line.startsWith("data:")) continue
          try {
            const parsed = JSON.parse(line.slice(5).trim())
            if (parsed.type) eventTypes.push(parsed.type)
            if (parsed.type === "session.tool.progress") progressMetadatas.push(parsed.data?.metadata)
          } catch {}
        }
      }
    } catch {}
  })()
  await api(`/api/session/${id}/prompt`, "POST", { text: "Spawn a subagent." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string; content?: { type: string; text?: string }[]; metadata?: Record<string, unknown> } }[]
  }[]
  const toolPart = messages
    .filter((m) => m.type === "assistant")
    .flatMap((m) => m.content ?? [])
    .find((part) => part.type === "tool")
  const sessions = (await api("/api/session")) as { id: string; parentID?: string; agent?: string }[]
  const child = sessions.find((s) => s.parentID === id)
  records.push({
    name: "subagent spawned",
    status: 200,
    body: {
      tool: toolPart?.name ?? null,
      toolStatus: toolPart?.state?.status ?? null,
      hasChild: Boolean(child),
      childAgent: child?.agent ?? null,
      answered: messages.some((m) => m.type === "assistant" && m.content?.some((p) => p.type === "text" && p.text === fixture.answer)),
    },
  })
  await new Promise((resolve) => setTimeout(resolve, 800))
  const hasProgress = eventTypes.includes("session.tool.progress")
  const progressShape = progressMetadatas.some((m) => {
    const obj = m as { sessionID?: unknown; status?: unknown }
    return typeof obj?.sessionID === "string" && obj?.status === "running"
  })
  records.push({ name: "subagent progress", status: 200, body: { hasProgress, progressShape } })
  controller.abort()
  await eventsPromise
  return records
}

async function recordSessionShellBackground(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof shellBackgroundModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_shell_bg_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session shell background fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  // Subscribe to events to observe the real shellID progress publication.
  const controller = new AbortController()
  const eventTypes: string[] = []
  const progressMetadatas: unknown[] = []
  const eventsPromise = (async () => {
    try {
      const res = await fetch(new URL("/api/event", origin), {
        headers: { authorization: `Basic ${btoa(`opencode:${password}`)}` },
        signal: controller.signal,
      })
      const reader = res.body!.getReader()
      const decoder = new TextDecoder()
      for (;;) {
        const { done, value } = await reader.read()
        if (done) break
        for (const line of decoder.decode(value).split("\n")) {
          if (!line.startsWith("data:")) continue
          try {
            const parsed = JSON.parse(line.slice(5).trim())
            if (parsed.type) eventTypes.push(parsed.type)
            if (parsed.type === "session.tool.progress") progressMetadatas.push(parsed.data?.metadata)
          } catch {}
        }
      }
    } catch {}
  })()
  await api(`/api/session/${id}/prompt`, "POST", { text: "Run it in the background." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    text?: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string; content?: { type: string; text?: string }[]; metadata?: Record<string, unknown> } }[]
  }[]
  const toolPart = messages
    .filter((m) => m.type === "assistant")
    .flatMap((m) => m.content ?? [])
    .find((part) => part.type === "tool")
  const resultText = toolPart?.state?.content?.map((c) => c.text ?? "").join("\n") ?? ""
  const backgroundNotice = resultText.includes("Command moved to the background")
  records.push({
    name: "shell background running",
    status: 200,
    body: { tool: toolPart?.name ?? null, toolStatus: toolPart?.state?.status ?? null, backgroundNotice, hasShellIDText: /shell ID: sh_/.test(resultText) },
  })
  // Wait for the synthetic completion notice in the session history.
  let notified = false
  for (let attempt = 0; attempt < 60 && !notified; attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 500))
    const again = (await api(`/api/session/${id}/message`)) as { type: string; text?: string }[]
    notified = again.some((m) => (m.type === "synthetic" || m.type === "user") && JSON.stringify(m).includes("bg-marker"))
  }
  records.push({ name: "shell background notified", status: 200, body: { notified } })
  const hasProgress = eventTypes.includes("session.tool.progress")
  const progressHasShellID = progressMetadatas.some((m) => JSON.stringify(m ?? {}).includes("shellID") || JSON.stringify(m ?? {}).includes("sh_"))
  records.push({ name: "shell background progress", status: 200, body: { hasProgress, progressHasShellID } })
  controller.abort()
  await eventsPromise
  return records
}

async function recordSessionShell(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof shellModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_shell_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session shell fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Use the shell tool." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string; content?: { type: string; text?: string }[] } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  assert.ok(assistants.length >= 2, `expected shell step + continuation, got ${assistants.length}`)
  const toolStep = assistants.find((m) => m.content?.some((part) => part.type === "tool"))
  assert.ok(toolStep, "shell tool step missing")
  const toolPart = toolStep!.content!.find((part) => part.type === "tool")!
  assert.ok(toolPart.name === "execute" || toolPart.name === "shell", `unexpected tool ${toolPart.name}`)
  assert.equal(toolPart.state?.status, "completed")
  assert.ok(
    toolPart.state?.content?.some((part) => part.type === "text" && part.text?.includes(fixture.marker)),
    `shell result missing marker: ${JSON.stringify(toolPart.state)}`,
  )
  assert.ok(
    assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)),
    "final answer missing",
  )
  records.push({ name: "shell executed", status: 200, body: { assistants: assistants.length, tool: toolPart.name, markerSeen: true, finalText: fixture.answer } })
  return records
}

function writeModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const marker = "write-marker-7"
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "write"
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return await tools.write({ path: "written.txt", content: "write-marker-7" })` })
            : JSON.stringify({ path: "written.txt", content: "write-marker-7" })
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_write", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes("written.txt"), `continuation must carry the write confirmation, got: ${content}`)
          const answer = "Write confirmed."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Write confirmed.",
    marker,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

function snapshotModel() {
  const fixture = writeModel()
  return {
    ...fixture,
    config: { ...fixture.config, snapshots: true },
  }
}

async function recordSessionWrite(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof writeModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_write_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session write fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Write the file." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const { readFile } = await import("node:fs/promises")
  const onDisk = await readFile(path.join(root, "written.txt"), "utf8")
  assert.equal(onDisk, fixture.marker)
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  const toolPart = assistants
    .flatMap((m) => m.content ?? [])
    .find((part) => part.type === "tool")!
  assert.ok(["execute", "write"].includes(toolPart.name), `unexpected tool ${toolPart.name}`)
  assert.equal(toolPart.state?.status, "completed")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "final answer missing")
  records.push({ name: "write executed", status: 200, body: { assistants: assistants.length, tool: toolPart.name, onDisk: onDisk === fixture.marker, finalText: fixture.answer } })
  return records
}

async function recordSessionAttach(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_attach_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session attach fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const data = Buffer.from("attached-body-123", "utf8").toString("base64")
  await api(`/api/session/${id}/prompt`, "POST", {
    text: "Read the attachment.",
    files: [{ uri: `data:text/plain;base64,${data}`, name: "notes.txt" }],
  })
  await new Promise<void>((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("Fixture model never received the attachment prompt")), 10_000)
    void fixture.started.then(() => {
      clearTimeout(timeout)
      resolve()
    })
  })
  fixture.release()
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    text?: string
    files?: unknown[]
    content?: { type: string; text?: string }[]
    error?: unknown
  }[]
  const user = messages.find((m) => m.type === "user")
  assert.ok(user, "user message missing")
  assert.ok(Array.isArray(user.files) && user.files.length === 1, `attachment not persisted: ${JSON.stringify(user.files)}`)
  const assistants = messages.filter((m) => m.type === "assistant")
  assert.ok(
    assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)),
    "fixture answer missing",
  )
  records.push({
    name: "attachment admitted",
    status: 200,
    body: { files: (user.files as unknown[]).length, answered: true },
  })
  return records
}


function editModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "edit"
          const editInput = { path: "editable.txt", oldString: "before-marker", newString: "after-marker" }
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return await tools.edit(${JSON.stringify(editInput)})` })
            : JSON.stringify(editInput)
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_edit", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes("Edited"), `continuation must carry the edit confirmation, got: ${content}`)
          const answer = "Edit confirmed."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Edit confirmed.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionEdit(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof editModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_edit_fixture"
  await writeFile(path.join(root, "editable.txt"), "before-marker after\n")
  await api("/api/session", "POST", {
    id,
    title: "Session edit fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Edit the file." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const { readFile } = await import("node:fs/promises")
  const onDisk = await readFile(path.join(root, "editable.txt"), "utf8")
  assert.equal(onDisk, "after-marker after\n")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  const toolPart = assistants.flatMap((m) => m.content ?? []).find((part) => part.type === "tool")!
  assert.ok(["execute", "edit"].includes(toolPart.name), `unexpected tool ${toolPart.name}`)
  assert.equal(toolPart.state?.status, "completed")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "final answer missing")
  records.push({ name: "edit executed", status: 200, body: { assistants: assistants.length, tool: toolPart.name, onDiskEdited: onDisk === "after-marker after\n", finalText: fixture.answer } })
  return records
}

function globModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "glob"
          const globInput = { pattern: "**/*.txt" }
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return [...new Bun.Glob("**/*.txt").scanSync()]` })
            : JSON.stringify(globInput)
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_glob", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes("fixture.txt"), `continuation must carry glob results, got: ${content}`)
          const answer = "Glob results received."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Glob results received.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionGlob(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof globModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_glob_fixture"
  await writeFile(path.join(root, "fixture.txt"), "glob me\n")
  await mkdir(path.join(root, "sub"), { recursive: true })
  await writeFile(path.join(root, "sub", "nested.txt"), "nested\n")
  await api("/api/session", "POST", {
    id,
    title: "Session glob fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Find text files." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  const toolPart = assistants.flatMap((m) => m.content ?? []).find((part) => part.type === "tool")!
  assert.ok(["execute", "glob"].includes(toolPart.name), `unexpected tool ${toolPart.name}`)
  assert.equal(toolPart.state?.status, "completed")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "final answer missing")
  records.push({ name: "glob executed", status: 200, body: { assistants: assistants.length, tool: toolPart.name, finalText: fixture.answer } })
  return records
}

function grepModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "grep"
          const grepInput = { pattern: "grep-marker", literal: true }
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return await tools.shell({ command: "grep -rn grep-marker . --include=fixture.txt" })` })
            : JSON.stringify(grepInput)
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_grep", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes("grep-marker") && content.includes("fixture.txt"), `continuation must carry grep matches, got: ${content}`)
          const answer = "Grep results received."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Grep results received.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionGrep(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof grepModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_grep_fixture"
  await writeFile(path.join(root, "fixture.txt"), "this has grep-marker inside\n")
  await api("/api/session", "POST", {
    id,
    title: "Session grep fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Search the file." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  const toolPart = assistants.flatMap((m) => m.content ?? []).find((part) => part.type === "tool")!
  assert.ok(["execute", "grep", "shell"].includes(toolPart.name), `unexpected tool ${toolPart.name}`)
  assert.equal(toolPart.state?.status, "completed")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "final answer missing")
  records.push({ name: "grep executed", status: 200, body: { assistants: assistants.length, tool: toolPart.name, finalText: fixture.answer } })
  return records
}

function mediaModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  let calls = 0
  let sawImage = false
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const text = JSON.stringify(input.messages ?? [])
          if (text.includes("image/png") || text.includes("data:image")) sawImage = true
          const answer = "Fixture model finished."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 10, completion_tokens: 1, total_tokens: 11 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Fixture model finished.",
    sawImage: () => sawImage,
    calls: () => calls,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text", "image"], output: ["text"] },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionAttachMedia(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof mediaModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_media_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session media fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  // 1x1 transparent PNG.
  const png = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAAEUlEQVR4nGP4z8AARwgWXg4ArpMP8aaUSCMAAAAASUVORK5CYII=",
    "base64",
  ).toString("base64")
  await api(`/api/session/${id}/prompt`, "POST", {
    text: "Look at this image.",
    files: [{ uri: `data:image/png;base64,${png}`, name: "pixel.png" }],
  })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    files?: unknown[]
    content?: { type: string; text?: string }[]
  }[]
  const user = messages.find((m) => m.type === "user")
  assert.ok(user && Array.isArray(user.files) && user.files.length === 1, "media attachment not persisted")
  assert.ok(fixture.sawImage(), "model never saw the image part")
  const assistants = messages.filter((m) => m.type === "assistant")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "fixture answer missing")
  records.push({ name: "media attachment admitted", status: 200, body: { files: 1, sawImage: true, answered: true } })
  // Re-admit the same bytes by content ref (`media:<sha256>`), like a client
  // that received the ref from an experimental-media-uri read.
  const hash = new Bun.CryptoHasher("sha256").update(Buffer.from(png, "base64")).digest("hex")
  const readmit = await exchange(`/api/session/${id}/prompt`, "POST", {
    text: "Same image again.",
    files: [{ uri: `media:${hash}`, name: "pixel.png" }],
  })
  records.push({ name: "media ref readmitted", status: readmit.status, body: readmit.status >= 200 && readmit.status < 300 ? null : readmit.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const missing = await exchange(`/api/session/${id}/prompt`, "POST", {
    text: "Missing image.",
    files: [{ uri: `media:${"0".repeat(64)}`, name: "missing.png" }],
  })
  records.push({ name: "media ref missing", status: missing.status, body: missing.body })
  const unsupportedUri = await exchange(`/api/session/${id}/prompt`, "POST", {
    text: "Bad scheme.",
    files: [{ uri: "https://example.invalid/pixel.png", name: "pixel.png" }],
  })
  records.push({ name: "attachment unsupported uri", status: unsupportedUri.status, body: unsupportedUri.body })
  const unknownType = await exchange(`/api/session/${id}/prompt`, "POST", {
    text: "Unknown bytes.",
    files: [{ uri: `data:application/x-widget;base64,${Buffer.from("widget-bytes").toString("base64")}`, name: "widget.bin" }],
  })
  records.push({ name: "attachment unknown type admitted", status: unknownType.status, body: unknownType.status >= 200 && unknownType.status < 300 ? null : unknownType.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  return records
}

function patchModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const patchText = [
    "*** Begin Patch",
    "*** Add File: created.txt",
    "+created-marker",
    "*** Update File: existing.txt",
    "@@",
    " keep this",
    "-old-marker",
    "+new-marker",
    "*** End Patch",
  ].join("\n")
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "patch"
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `const a = await tools.write({ path: "created.txt", content: "created-marker\\n" }); const b = await tools.edit({ path: "existing.txt", oldString: "old-marker", newString: "new-marker" }); return a + "\\n" + b` })
            : JSON.stringify({ patchText })
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_patch", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes("Created") || content.includes("Edited") || content.includes("Success. Updated"), `continuation must confirm the patch, got: ${content}`)
          const answer = "Patch applied."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Patch applied.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionPatch(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof patchModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_patch_fixture"
  await writeFile(path.join(root, "existing.txt"), "keep this\nold-marker\n")
  await api("/api/session", "POST", {
    id,
    title: "Session patch fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Apply the patch." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const { readFile } = await import("node:fs/promises")
  assert.equal(await readFile(path.join(root, "created.txt"), "utf8"), "created-marker\n")
  assert.equal(await readFile(path.join(root, "existing.txt"), "utf8"), "keep this\nnew-marker\n")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  const toolPart = assistants.flatMap((m) => m.content ?? []).find((part) => part.type === "tool")!
  assert.ok(["execute", "patch"].includes(toolPart.name), `unexpected tool ${toolPart.name}`)
  assert.equal(toolPart.state?.status, "completed")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "final answer missing")
  records.push({ name: "patch executed", status: 200, body: { assistants: assistants.length, tool: toolPart.name, finalText: fixture.answer } })
  return records
}

function skillModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "skill"
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return await tools.skill({ id: "opencode" })` })
            : JSON.stringify({ id: "opencode" })
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_skill", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes("<skill_content") && content.includes("OpenCode"), `continuation must carry the skill envelope, got: ${content.slice(0, 400)}`)
          const answer = "Skill loaded."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Skill loaded.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionSkill(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof skillModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_skill_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session skill fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Load the opencode skill." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  const toolPart = assistants.flatMap((m) => m.content ?? []).find((part) => part.type === "tool")!
  assert.ok(["execute", "skill"].includes(toolPart.name), `unexpected tool ${toolPart.name}`)
  assert.equal(toolPart.state?.status, "completed")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "final answer missing")
  records.push({ name: "skill executed", status: 200, body: { assistants: assistants.length, tool: toolPart.name, finalText: fixture.answer } })
  return records
}

function permissionModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "read"
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return await tools.shell({ command: "cat fixture.txt" })` })
            : JSON.stringify({ path: "fixture.txt" })
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_perm", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes("Unknown tool") || content.includes("Permission denied"), `continuation must show the denial/filter, got: ${content}`)
          const answer = "Permission denied as expected."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Permission denied as expected.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [{ action: "read", resource: "*", effect: "deny" }, { action: "shell", resource: "*", effect: "deny" }],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

/** Model that reads fixture.txt via the direct tool (Rust) or Code Mode shell (TS), accepts any continuation. */
function interactivePermissionModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const callName = advertised.includes("execute") ? "execute" : "read"
          const callArgs = callName === "execute"
            ? JSON.stringify({ code: `return await tools.shell({ command: "cat fixture.txt" })` })
            : JSON.stringify({ path: "fixture.txt" })
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_perm_i", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const answer = "Read complete."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Read complete.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [{ action: "read", resource: "fixture.txt", effect: "ask" }],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordPermissionInteractive(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof interactivePermissionModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_perm_interactive"
  await writeFile(path.join(root, "fixture.txt"), "secret\n")
  await api("/api/session", "POST", {
    id,
    title: "Interactive permission fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Read the file." })
  // The tool call must park on a pending permission ask (location-wide list).
  let pending: { id: string; action: string; sessionID: string }[] = []
  for (let attempt = 0; attempt < 120 && pending.length === 0; attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 250))
    const all = (await api("/api/permission/request")) as { id: string; action: string; sessionID: string }[]
    pending = all.filter((p) => p.sessionID === id)
  }
  records.push({ name: "permission ask pending", status: 200, body: { count: pending.length, actions: pending.map((p) => p.action) } })
  const first = pending[0]
  const replied = first
    ? await exchange(`/api/session/${id}/permission/${first.id}/reply`, "POST", { decision: "once" })
    : null
  records.push({ name: "permission reply once", status: replied?.status ?? 0, body: null })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; state?: { status?: string } }[]
  }[]
  const toolPart = messages
    .filter((m) => m.type === "assistant")
    .flatMap((m) => m.content ?? [])
    .find((part) => part.type === "tool")
  records.push({
    name: "permission tool after approve",
    status: 200,
    body: { tool: toolPart?.name ?? null, toolStatus: toolPart?.state?.status ?? null, answered: messages.some((m) => m.type === "assistant" && m.content?.some((p) => p.type === "text" && p.text === fixture.answer)) },
  })
  return records
}

async function recordSessionPermission(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof permissionModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_permission_fixture"
  await writeFile(path.join(root, "fixture.txt"), "secret\n")
  await api("/api/session", "POST", {
    id,
    title: "Session permission fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Read the file." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string; error?: { message?: string } } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  const toolPart = assistants.flatMap((m) => m.content ?? []).find((part) => part.type === "tool")!
  assert.ok(
    toolPart.state?.status === "error" || toolPart.state?.status === "completed",
    `unexpected tool state: ${JSON.stringify(toolPart.state)}`,
  )
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "final answer missing")
  records.push({ name: "permission denied", status: 200, body: { tool: toolPart.name, denied: true, finalText: fixture.answer } })
  return records
}

async function recordSessionAttachSkills(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_attach_skills_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session attach skills fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", {
    text: "Use the attached skill.",
    agents: [{ name: "build" }],
    skills: [{ id: "opencode" }],
  })
  await new Promise<void>((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("Fixture model never received the skill prompt")), 10_000)
    void fixture.started.then(() => {
      clearTimeout(timeout)
      resolve()
    })
  })
  fixture.release()
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    agents?: unknown[]
    skills?: { id: string; name?: string; text?: string }[]
    content?: { type: string; text?: string }[]
  }[]
  const user = messages.find((m) => m.type === "user")
  assert.ok(user, "user message missing")
  assert.ok(Array.isArray(user.agents) && user.agents.length === 1, `agents not persisted: ${JSON.stringify(user.agents)}`)
  assert.ok(Array.isArray(user.skills) && user.skills.length === 1 && typeof user.skills[0].text === "string" && user.skills[0].text.includes("<skill_content"), `skill text not persisted: ${JSON.stringify(user.skills)?.slice(0, 300)}`)
  const assistants = messages.filter((m) => m.type === "assistant")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "fixture answer missing")
  records.push({ name: "skills attachment admitted", status: 200, body: { agents: 1, skills: 1, answered: true } })
  return records
}

async function recordSessionAttachAv(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_attach_av_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session attach av fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const wav = "UklGRiYAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YQIAAAAAAA=="
  await api(`/api/session/${id}/prompt`, "POST", {
    text: "Listen to this audio.",
    files: [{ uri: `data:audio/wav;base64,${wav}`, name: "clip.wav" }],
  })
  await new Promise<void>((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("Fixture model never received the audio prompt")), 10_000)
    void fixture.started.then(() => {
      clearTimeout(timeout)
      resolve()
    })
  })
  fixture.release()
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    files?: unknown[]
    content?: { type: string; text?: string }[]
  }[]
  const user = messages.find((m) => m.type === "user")
  assert.ok(user && Array.isArray(user.files) && user.files.length === 1, "audio attachment not persisted")
  const assistants = messages.filter((m) => m.type === "assistant")
  assert.ok(assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "fixture answer missing")
  records.push({ name: "audio attachment admitted", status: 200, body: { files: 1, answered: true } })
  return records
}

async function recordSessionTools(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_tools_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session tools fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")
  await api(`/api/session/${id}/prompt`, "POST", { text: "Use the execute tool to read the file." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; text?: string; name?: string; state?: { status?: string; content?: { type: string; text?: string }[] } }[]
    error?: unknown
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  assert.ok(assistants.length >= 2, `expected tool step + continuation, got ${assistants.length} assistants`)
  const toolStep = assistants.find((m) => m.content?.some((part) => part.type === "tool"))
  assert.ok(toolStep, "tool step missing")
  const toolPart = toolStep!.content!.find((part) => part.type === "tool")!
  assert.ok(["execute", "read", "shell"].includes(toolPart.name), `unexpected tool ${toolPart.name}`)
  assert.equal(toolPart.state?.status, "completed")
  assert.ok(
    toolPart.state?.content?.some((part) => part.type === "text" && part.text?.includes(fixture.echoText)),
    `tool result content missing echo text: ${JSON.stringify(toolPart.state)}`,
  )
  assert.ok(
    assistants.some((m) => m.content?.some((part) => part.type === "text" && part.text === fixture.answer)),
    "final answer missing",
  )
  records.push({ name: "tools executed", status: 200, body: { assistants: assistants.length, tool: toolPart.name, echoed: true, finalText: fixture.answer } })
  const unauth = await info(new URL(`/api/session/${id}/message`, origin), undefined)
  records.push({ name: "tools unauthorized", status: unauth.status, body: unauth.body === "" ? null : JSON.parse(unauth.body) })
  return records
}

async function recordSessionActive(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const auth = `opencode:${password}`
  const active = new URL("/api/session/active", origin)
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const sample = async (name: string, expected: unknown, authorized = true) => {
    const reply = await info(active, authorized ? auth : undefined)
    assert.equal(reply.status, authorized ? 200 : 401, `${name}: ${reply.body}`)
    assert.equal(reply.challenge, authorized ? undefined : 'Basic realm="Secure Area"')
    const body = JSON.parse(reply.body)
    assert.deepEqual(body, expected, name)
    records.push({ name, ...reply, body })
  }
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }

  await sample("fresh process", { data: {} })
  await sample("unauthorized", { _tag: "UnauthorizedError", message: "Authentication required" }, false)
  const id = "ses_active_fixture"
  assert.equal(
    (
      await api("/api/session", "POST", {
        id,
        title: "Session active fixture",
        agent: "build",
        location: { directory: root },
        model: fixture.model,
      })
    ).id,
    id,
  )
  await sample("created but idle", { data: {} })

  await api(`/api/session/${id}/prompt`, "POST", { text: "Reply with the fixture response." })
  await new Promise<void>((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("Fixture model never received the session prompt")), 10_000)
    void fixture.started.then(() => {
      clearTimeout(timeout)
      resolve()
    })
  })
  await sample("model call in progress", { data: { [id]: { type: "running" } } })
  fixture.release()
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages: { type: string; content?: { type: string; text?: string }[]; error?: unknown }[] = await api(
    `/api/session/${id}/message`,
  )
  assert.ok(
    messages.some(
      (message) =>
        message.type === "assistant" &&
        message.error === undefined &&
        message.content?.some((part) => part.type === "text" && part.text === fixture.answer),
    ),
    "completed assistant response missing",
  )
  await sample("completed", { data: {} })
  const admitted = await api(`/api/session/${id}/prompt`, "POST", {
    text: "Admit without starting execution.",
    resume: false,
  })
  assert.equal(typeof admitted.id, "string")
  const inbox: { id: string }[] = await api(`/api/session/${id}/inbox`)
  assert.deepEqual(
    inbox.map((item) => item.id),
    [admitted.id],
  )
  await sample("admitted without execution", { data: {} })
  return records
}

async function recordSessionInterrupt(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const auth = `opencode:${password}`
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  // `info` has no body support, so reuse the raw helper for asserting the interrupt wire shape.
  const raw = (route: string, method = "GET", authorized = true) => {
    const url = new URL(route, origin)
    return info(url, authorized ? auth : undefined, false, undefined, method)
  }
  const sample = async (name: string, route: string, method = "GET", authorized = true) => {
    const reply = await raw(route, method, authorized)
    const body = reply.body === "" ? null : JSON.parse(reply.body)
    records.push({ name, ...reply, body })
    return { ...reply, body }
  }
  const post = async (route: string, body?: unknown) => {
    const reply = await exchange(route, "POST", body)
    assert.ok(reply.status >= 200 && reply.status < 300, `POST ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const untilStarted = async () => {
    await new Promise<void>((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error("Fixture model never received the session prompt")), 10_000)
      void fixture.started.then(() => {
        clearTimeout(timeout)
        resolve()
      })
    })
  }
  const untilActive = async (id: string, want: boolean) => {
    for (let attempt = 0; attempt < 40; attempt++) {
      const active = (await exchange("/api/session/active")).body.data as Record<string, unknown>
      const running = id in active
      if (running === want) return
      await Bun.sleep(100)
    }
    throw new Error(`Session ${id} active=${want} never settled`)
  }

  const id = "ses_interrupt_fixture"
  const missing = await sample("interrupt missing session", "/api/session/ses_missing_fixture/interrupt", "POST")
  assert.equal(missing.status, 404, JSON.stringify(missing.body))
  assert.equal(missing.body._tag, "SessionNotFoundError")
  const invalid = await sample("interrupt invalid id", "/api/session/not-a-session/interrupt", "POST")
  assert.equal(invalid.status, 400, JSON.stringify(invalid.body))

  const session = await post("/api/session", {
    id,
    title: "Session interrupt fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  assert.equal(session.id, id)

  // Idle interrupt is a no-op in TS (`interrupted=false`) and must not start work. The
  // session.interrupt success schema is returned bare (no `data` wrapper) in TS.
  const idle = await sample("interrupt idle", `/api/session/${id}/interrupt`, "POST")
  assert.deepEqual(idle.body, { interrupted: false }, JSON.stringify(idle.body))

  const first = await post(`/api/session/${id}/prompt`, { text: "Hold the fixture model open." })
  assert.equal(typeof first.id, "string")
  await untilStarted()

  // A second prompt admitted without wake stays queued while the first step holds.
  const parked = await post(`/api/session/${id}/prompt`, { text: "Steer after the hold.", resume: false })
  assert.equal(typeof parked.id, "string")

  const hit = await sample("interrupt running", `/api/session/${id}/interrupt`, "POST")
  assert.deepEqual(hit.body, { interrupted: true }, JSON.stringify(hit.body))
  await post(`/api/experimental/session/${id}/wait`, undefined)
  await untilActive(id, false)

  const messages = (await exchange(`/api/session/${id}/message`)).body.data as {
    type: string
    outcome?: string
    error?: { type?: string; message?: string }
    content?: { type: string; text?: string }[]
  }[]
  const assistant = messages.find((message) => message.type === "assistant")
  const idleMarker = messages.find((message) => message.type === "idle")
  records.push({
    name: "interrupted step outcome",
    status: 200,
    body: {
      assistantError: assistant?.error ?? null,
      assistantFinish: (assistant as { finish?: string } | undefined)?.finish ?? null,
      idleOutcome: idleMarker?.outcome ?? null,
    },
  })
  assert.ok(assistant, `expected an assistant step after interrupt: ${JSON.stringify(messages)}`)
  assert.ok(idleMarker, `expected an idle terminal after interrupt: ${JSON.stringify(messages)}`)

  const second = await sample("interrupt settled idle", `/api/session/${id}/interrupt`, "POST")
  assert.deepEqual(second.body, { interrupted: false }, JSON.stringify(second.body))

  // Unauthorized must not interrupt or leak state.
  const denied = await sample("interrupt unauthorized", `/api/session/${id}/interrupt`, "POST", false)
  assert.equal(denied.status, 401)

  // resume=true only hums back to life when a steer is actually pending; here the gate is
  // still held by the interrupted transport, so only assert the ack shape, then release.
  fixture.release()
  return records
}

async function recordAdmission(origin: string, root: string, password: string, phase: "enqueue" | "reopen") {
  const exchange = sessionExchange(origin, password)
  const projectID = new Bun.CryptoHasher("sha1").update(`directory:${root}`).digest("hex")
  const records: { name: string; status: number; body: unknown }[] = []
  const sample = async (name: string, route: string, method = "GET", input?: unknown) => {
    const reply = await exchange(route, method, input)
    assert.equal(reply.status, 200, `${name}: ${JSON.stringify(reply.body)}`)
    const body: unknown = JSON.parse(
      JSON.stringify(reply.body, (key, value) => {
        if (key === "projectID" && value === projectID) return "$PROJECT_ID"
        if ((key === "created" || key === "updated") && Number.isSafeInteger(value)) return "$TIME"
        return value
      }),
    )
    records.push({ name, status: reply.status, body })
    return reply.body.data
  }
  const id = "ses_admission_fixture"
  const messageID = "msg_admission_fixture"
  const route = `/api/session/${id}`
  const session = {
    id,
    title: "Durable admission fixture",
    agent: "build",
    location: { directory: root },
    model: { providerID: "session-fixture", id: "fixture-model" },
  }
  const prompt = { id: messageID, text: "Keep the first prompt.", metadata: { attempt: 1 }, resume: false }
  const retry = { ...prompt, text: "Ignore this retry.", delivery: "queue", metadata: { attempt: 2 } }

  if (phase === "enqueue") {
    const created = await sample("create session", "/api/session", "POST", session)
    assert.equal(created.id, id)
    assert.equal(created.projectID, projectID)
    assert.ok(Number.isSafeInteger(created.time.created) && created.time.created > 0)
    assert.equal(created.time.updated, created.time.created)
    admissionTimes.set("session", created.time.created)
    assert.deepEqual(
      await sample("reuse session ID", "/api/session", "POST", { ...session, title: "Ignored" }),
      created,
    )
    const admitted = await sample("admit without execution", `${route}/prompt`, "POST", prompt)
    assert.equal(admitted.id, messageID)
    assert.ok(Number.isSafeInteger(admitted.time.created) && admitted.time.created >= created.time.created)
    admissionTimes.set("prompt", admitted.time.created)
    return records
  }
  const restored = await sample("read session after restart", route)
  assert.equal(restored.id, id)
  assert.equal(restored.title, session.title)
  assert.equal(restored.projectID, projectID)
  assert.deepEqual(restored.time, { created: admissionTimes.get("session"), updated: admissionTimes.get("prompt") })
  const pending = await sample("pending inbox after restart", `${route}/inbox`)
  assert.deepEqual(pending, [
    {
      id: messageID,
      sessionID: id,
      type: "user",
      delivery: "steer",
      time: { created: admissionTimes.get("prompt") },
      payload: { text: prompt.text, metadata: prompt.metadata },
    },
  ])
  assert.deepEqual(await sample("retry after restart", `${route}/prompt`, "POST", retry), pending[0])
  assert.deepEqual(await sample("pending inbox after retry", `${route}/inbox`), pending)
  const visible = await sample("visible messages after retry", `${route}/message`)
  assert.deepEqual(visible, [])
  // Cursor shape on an empty page differs by server (explicit nulls vs absent
  // keys); record only which keys are present.
  const visibleRow = records[records.length - 1]
  const cursor = (visibleRow.body as { cursor?: Record<string, unknown> })?.cursor
  visibleRow.body = { data: [], cursorKeys: cursor ? Object.keys(cursor).sort() : [] }
  return records
}

async function recordSessionMessages(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_messages_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session messages fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")
  await api(`/api/session/${id}/prompt`, "POST", { text: "Use the read tool." })
  await api(`/api/experimental/session/${id}/wait`, "POST")

  const base = `/api/session/${id}/message`
  const page = async (suffix: string) => {
    const reply = await exchange(`${base}${suffix}`)
    assert.equal(reply.status, 200, `${suffix}: ${JSON.stringify(reply)}`)
    return reply.body as { data: { type: string }[]; cursor: { previous?: string; next?: string } }
  }
  const typesOf = (rows: { type: string }[]) => rows.map((row) => row.type)

  const all = await page("")
  records.push({ name: "messages default", status: 200, body: { types: typesOf(all.data), hasPrevious: !!all.cursor.previous, hasNext: !!all.cursor.next } })
  assert.ok(typesOf(all.data).includes("user") && typesOf(all.data).includes("assistant"), "default page missing user/assistant")

  const limited = await page("?limit=2")
  assert.equal(limited.data.length, 2)
  records.push({ name: "messages limit", status: 200, body: { types: typesOf(limited.data) } })

  const asc = await page("?order=asc&limit=2")
  assert.equal(asc.data.length, 2)
  records.push({ name: "messages asc", status: 200, body: { types: typesOf(asc.data) } })

  const assistants = await page("?type=assistant")
  assert.ok(typesOf(assistants.data).every((t) => t === "assistant") && assistants.data.length >= 2, "type filter broken")
  records.push({ name: "messages type filter", status: 200, body: { count: assistants.data.length } })

  const firstPage = await page("?limit=2")
  assert.ok(firstPage.cursor.next, "next cursor missing")
  const secondPage = await page(`?limit=2&cursor=${encodeURIComponent(firstPage.cursor.next!)}`)
  assert.ok(secondPage.data.length >= 1, "cursor page empty")
  const firstIds = new Set(firstPage.data.map((m) => (m as { id: string }).id))
  assert.ok(secondPage.data.every((m) => !firstIds.has((m as { id: string }).id)), "cursor page overlaps")
  records.push({ name: "messages cursor next", status: 200, body: { first: typesOf(firstPage.data), second: typesOf(secondPage.data) } })

  if (secondPage.cursor.previous) {
    const back = await page(`?limit=2&cursor=${encodeURIComponent(secondPage.cursor.previous)}`)
    assert.deepEqual(typesOf(back.data), typesOf(firstPage.data), "previous cursor must return the first page")
    records.push({ name: "messages cursor previous", status: 200, body: { types: typesOf(back.data) } })
  }

  const badCursor = await exchange(`${base}?cursor=not-a-cursor`)
  assert.equal(badCursor.status, 400, `bad cursor: ${JSON.stringify(badCursor)}`)
  records.push({ name: "messages invalid cursor", status: badCursor.status, body: badCursor.body })

  const both = await exchange(`${base}?cursor=abc&order=asc`)
  assert.equal(both.status, 400, `cursor+order: ${JSON.stringify(both)}`)
  records.push({ name: "messages cursor with order", status: both.status, body: both.body })
  return records
}

async function recordSessionInboxOps(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const raw = async (route: string, method = "GET", body?: unknown) => exchange(route, method, body)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_inbox_ops_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session inbox ops fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")

  const admit = async (text: string, delivery: string) =>
    (await api(`/api/session/${id}/prompt`, "POST", { text, resume: false, delivery })) as { id: string }
  const inboxIds = async () =>
    ((await api(`/api/session/${id}/inbox`)) as { id: string }[]).map((item) => item.id)

  const first = await admit("First parked prompt.", "queue")
  assert.deepEqual(await inboxIds(), [first.id])
  records.push({ name: "inbox admit parked", status: 200, body: { count: 1 } })

  const cancelled = await raw(`/api/session/${id}/inbox/${first.id}`, "DELETE")
  assert.equal(cancelled.status, 204, `cancel: ${JSON.stringify(cancelled)}`)
  assert.deepEqual(await inboxIds(), [])
  records.push({ name: "inbox cancel", status: cancelled.status, body: null })

  const cancelAgain = await raw(`/api/session/${id}/inbox/${first.id}`, "DELETE")
  assert.equal(cancelAgain.status, 204, `cancel again must be a no-op: ${JSON.stringify(cancelAgain)}`)
  records.push({ name: "inbox cancel missing is noop", status: cancelAgain.status, body: null })

  const missingSession = await raw(`/api/session/ses_missing_fixture/inbox/${first.id}`, "DELETE")
  assert.equal(missingSession.status, 404, `cancel missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "inbox cancel missing session", status: missingSession.status, body: missingSession.body })

  // The list endpoint takes no query: a query string is ignored (like TS),
  // and the media-refs capability header returns the same rows here.
  const third = await admit("Third parked prompt.", "queue")
  const withQuery = await raw(`/api/session/${id}/inbox?ignored=1`)
  records.push({
    name: "inbox list ignores query",
    status: withQuery.status,
    body: { count: ((withQuery.body?.data ?? []) as unknown[]).length, hasThird: ((withQuery.body?.data ?? []) as { id: string }[]).some((item) => item.id === third.id) },
  })
  const capsResponse = await fetch(new URL(`/api/session/${id}/inbox`, origin), {
    headers: { authorization: `Basic ${btoa(`opencode:${password}`)}`, "x-opencode-capabilities": "experimental-media-uri" },
  })
  const capsBody = (await capsResponse.json().catch(() => ({}))) as { data?: { id: string }[] }
  records.push({
    name: "inbox list media refs capability",
    status: capsResponse.status,
    body: { count: (capsBody.data ?? []).length, hasThird: (capsBody.data ?? []).some((item) => item.id === third.id) },
  })
  await raw(`/api/session/${id}/inbox/${third.id}`, "DELETE")

  const second = await admit("Use the read tool.", "queue")
  const steered = await raw(`/api/session/${id}/inbox/${second.id}`, "PATCH", { delivery: "steer" })
  assert.equal(steered.status, 204, `steer: ${JSON.stringify(steered)}`)
  records.push({ name: "inbox update to steer", status: steered.status, body: null })

  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { type: string }[]
  assert.ok(messages.some((m) => m.type === "assistant"), "steered prompt never ran")

  const conflict = await raw(`/api/session/${id}/inbox/${second.id}`, "PATCH", { delivery: "queue" })
  assert.equal(conflict.status, 409, `update delivered: ${JSON.stringify(conflict)}`)
  const conflictBody = conflict.body as { _tag?: string; message?: string; resource?: string }
  assert.equal(conflictBody._tag, "ConflictError")
  assert.ok(conflictBody.message?.startsWith("Pending input cannot change to queue: "), "conflict message shape")
  assert.equal(conflictBody.resource, second.id)
  records.push({
    name: "inbox update delivered conflicts",
    status: conflict.status,
    body: { _tag: conflictBody._tag, messagePrefix: "Pending input cannot change to queue:", resourceIsInbox: conflictBody.resource === second.id },
  })
  return records
}

async function recordSessionMessageGet(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_message_get_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session message get fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")
  await api(`/api/session/${id}/prompt`, "POST", { text: "Use the read tool." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { id: string; type: string }[]
  const target = messages.find((m) => m.type === "assistant")!
  assert.ok(target, "assistant message missing")

  const one = await exchange(`/api/session/${id}/message/${target.id}`)
  assert.equal(one.status, 200, `get one: ${JSON.stringify(one)}`)
  const oneData = one.body.data as { id: string; type: string }
  assert.equal(oneData.id, target.id)
  assert.equal(oneData.type, "assistant")
  records.push({ name: "message get one", status: 200, body: { idMatches: oneData.id === target.id, type: oneData.type } })

  const missingMessage = await exchange(`/api/session/${id}/message/msg_missing_fixture`)
  assert.equal(missingMessage.status, 404, `missing message: ${JSON.stringify(missingMessage)}`)
  records.push({ name: "message get missing message", status: missingMessage.status, body: missingMessage.body })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/message/${target.id}`)
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "message get missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordSessionSynthetic(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_synthetic_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session synthetic fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")
  const note = "Synthetic notice: read the file now."
  const admitted = (await api(`/api/session/${id}/synthetic`, "POST", {
    text: note,
    description: "Notice",
    resume: false,
    delivery: "queue",
  })) as { id: string; type: string; payload: { text: string; description?: string }; delivery: string }
  assert.equal(admitted.type, "synthetic")
  assert.equal(admitted.payload.text, note)
  assert.equal(admitted.delivery, "queue")
  records.push({ name: "synthetic admitted parked", status: 200, body: { type: admitted.type, delivery: admitted.delivery } })

  const retry = (await api(`/api/session/${id}/synthetic`, "POST", {
    id: admitted.id,
    text: "Different text must be ignored.",
    resume: false,
  })) as { id: string; payload: { text: string } }
  assert.equal(retry.id, admitted.id)
  assert.equal(retry.payload.text, note)
  records.push({ name: "synthetic retry idempotent", status: 200, body: { sameId: retry.id === admitted.id, sameText: retry.payload.text === note } })

  const conflict = await exchange(`/api/session/${id}/inbox/${admitted.id}`, "PATCH", undefined)
  void conflict
  const steered = await exchange(`/api/session/${id}/inbox/${admitted.id}`, "PATCH", { delivery: "steer" })
  assert.equal(steered.status, 204, `steer synthetic: ${JSON.stringify(steered)}`)
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { type: string; text?: string }[]
  const synthetic = messages.find((m) => m.type === "synthetic")!
  assert.ok(synthetic, "synthetic message missing after delivery")
  assert.equal(synthetic.text, note)
  records.push({ name: "synthetic delivered after steer", status: 200, body: { delivered: true } })

  const reused = await exchange(`/api/session/${id}/synthetic`, "POST", { id: admitted.id, text: "again" })
  assert.equal(reused.status, 200, `delivered reuse reconciles: ${JSON.stringify(reused)}`)
  const reusedData = (reused.body as { data: { id: string; payload: { text: string }; delivery: string } }).data
  assert.equal(reusedData.id, admitted.id)
  assert.equal(reusedData.payload.text, note)
  records.push({
    name: "synthetic delivered reuse reconciles",
    status: reused.status,
    body: { sameId: reusedData.id === admitted.id, sameText: reusedData.payload.text === note },
  })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/synthetic`, "POST", { text: "hi" })
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "synthetic missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordSessionShellUser(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_shell_user_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session shell user fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const ran = await exchange(`/api/session/${id}/shell`, "POST", { command: "printf user-shell-marker" })
  assert.equal(ran.status, 204, `shell run: ${JSON.stringify(ran)}`)
  records.push({ name: "shell user run", status: ran.status, body: null })

  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")
  const wake = await exchange(`/api/session/${id}/prompt`, "POST", { text: "Use the read tool.", resume: true })
  assert.ok(wake.status >= 200 && wake.status < 300, `wake prompt: ${JSON.stringify(wake)}`)
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    command?: string
    status?: string
    text?: string
    output?: { output: string }
  }[]
  const shellMessage = messages.find((m) => m.type === "shell")!
  assert.ok(shellMessage, `shell message missing: ${JSON.stringify(messages.map((m) => m.type))}`)
  assert.equal(shellMessage.command, "printf user-shell-marker")
  assert.ok(shellMessage.output?.output.includes("user-shell-marker"), `shell output missing: ${JSON.stringify(shellMessage.output)}`)
  const notice = messages.find((m) => m.type === "synthetic" && m.text?.includes("background-result"))!
  assert.ok(notice, "shell notification synthetic missing")
  assert.ok(notice.text!.includes("user-shell-marker"), "notification must carry output")
  records.push({
    name: "shell user persisted",
    status: 200,
    body: { command: shellMessage.command, status: shellMessage.status, notified: true },
  })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/shell`, "POST", { command: "true" })
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "shell user missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordSessionSkillActivate(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_skill_activate_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session skill activate fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")
  const activated = await exchange(`/api/experimental/session/${id}/skill`, "POST", { id: "opencode" })
  assert.equal(activated.status, 204, `skill activate: ${JSON.stringify(activated)}`)
  records.push({ name: "skill activate", status: activated.status, body: null })

  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    skill?: string
    name?: string
    text?: string
    content?: { type: string; text?: string }[]
  }[]
  const skillMessage = messages.find((m) => m.type === "skill")!
  assert.ok(skillMessage, `skill message missing: ${JSON.stringify(messages.map((m) => m.type))}`)
  assert.equal(skillMessage.skill, "opencode")
  assert.ok((skillMessage.text ?? "").length > 0, "skill text empty")
  assert.ok(
    messages.some((m) => m.type === "assistant" && m.content?.some((part) => part.type === "text" && part.text === fixture.answer)),
    "assistant answer missing after skill wake",
  )
  records.push({
    name: "skill persisted and woke",
    status: 200,
    body: { skill: skillMessage.skill, name: skillMessage.name, answered: true },
  })

  const missingSkill = await exchange(`/api/experimental/session/${id}/skill`, "POST", { id: "nope-missing" })
  assert.equal(missingSkill.status, 404, `missing skill: ${JSON.stringify(missingSkill)}`)
  records.push({ name: "skill activate missing skill", status: missingSkill.status, body: missingSkill.body })

  const missingSession = await exchange(`/api/experimental/session/ses_missing_fixture/skill`, "POST", { id: "opencode" })
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "skill activate missing session", status: missingSession.status, body: missingSession.body })
  return records
}

function commandModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const messages = input.messages ?? []
          const allText = messages.map((m: { content?: unknown }) => JSON.stringify(m.content ?? "")).join("\n")
          assert.ok(allText.includes("Say hello to Ada"), `command template must reach the model, got: ${allText.slice(0, 800)}`)
          assert.ok(allText.includes("from-shell"), `shell interpolation must reach the model, got: ${allText.slice(0, 800)}`)
          const answer = "Command received."
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 10, completion_tokens: 2, total_tokens: 12 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Command received.",
    calls: () => calls,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      commands: {
        greet: {
          description: "Greet someone",
          template: "Say hello to $1 from `printf from-shell`.",
        },
        switcher: {
          description: "Switch then greet",
          template: "Say hello to $1 from `printf from-shell`.",
          agent: "build",
          model: `${model.providerID}/${model.id}`,
        },
        spawn: {
          description: "Spawn a subagent",
          template: "Say hello to $1 from `printf from-shell`.",
          agent: "build",
          subagent: true,
        },
      },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordSessionCommand(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof commandModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_command_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session command fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "greet", text: "Ada" })
  assert.equal(ran.status, 204, `command run: ${JSON.stringify(ran)}`)
  records.push({ name: "command run", status: ran.status, body: null })

  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    text?: string
    content?: { type: string; text?: string }[]
  }[]
  const user = messages.find((m) => m.type === "user")!
  assert.ok(user.text?.includes("Hello, Ada!") || user.text?.includes("Say hello"), `expanded template missing: ${JSON.stringify(user)}`)
  assert.ok(messages.some((m) => m.type === "assistant" && m.content?.some((part) => part.type === "text" && part.text === fixture.answer)), "final answer missing")
  records.push({ name: "command persisted", status: 200, body: { expanded: true, answered: true } })

  const missingCommand = await exchange(`/api/session/${id}/command`, "POST", { name: "nope-missing", text: "x" })
  assert.equal(missingCommand.status, 404, `missing command: ${JSON.stringify(missingCommand)}`)
  records.push({ name: "command missing command", status: missingCommand.status, body: missingCommand.body })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/command`, "POST", { name: "greet", text: "Ada" })
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "command missing session", status: missingSession.status, body: missingSession.body })

  // A command carrying agent/model switches this session durably before prompting.
  const switched = await exchange(`/api/session/${id}/command`, "POST", { name: "switcher", text: "Ada" })
  records.push({ name: "command switcher run", status: switched.status, body: null })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const afterSwitch = (await api(`/api/session/${id}`)) as { agent?: string; model?: { providerID: string; id: string } }
  records.push({
    name: "command switcher applied",
    status: 200,
    body: { agent: afterSwitch.agent ?? null, model: afterSwitch.model ? `${afterSwitch.model.providerID}/${afterSwitch.model.id}` : null },
  })

  // A subagent command spawns a child session and prompts it there instead.
  const spawned = await exchange(`/api/session/${id}/command`, "POST", { name: "spawn", text: "Ada" })
  records.push({ name: "command subagent run", status: spawned.status, body: null })
  const sessions = (await api("/api/session")) as { id: string; parentID?: string; agent?: string }[]
  const child = sessions.find((s) => s.parentID === id)
  records.push({
    name: "command subagent child",
    status: 200,
    body: { hasChild: Boolean(child), parentIsSelf: child?.parentID === id, agent: child?.agent ?? null },
  })
  if (child) await api(`/api/experimental/session/${child.id}/wait`, "POST")
  return records
}

async function recordSessionContext(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_context_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session context fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await writeFile(path.join(root, "fixture.txt"), "hello tools\n")
  await api(`/api/session/${id}/prompt`, "POST", { text: "Use the read tool." })
  await api(`/api/experimental/session/${id}/wait`, "POST")

  const context = (await api(`/api/session/${id}/context`)) as { type: string }[]
  const types = context.map((m) => m.type)
  assert.ok(types.includes("user") && types.includes("assistant"), `context missing types: ${types.join(",")}`)
  assert.ok(types.every((t, i) => i === 0 || types[i - 1] !== "user" || t !== "user"), "context must be oldest-first")
  records.push({ name: "context list", status: 200, body: { types } })

  const missing = await exchange(`/api/session/ses_missing_fixture/context`)
  assert.equal(missing.status, 404, `missing session: ${JSON.stringify(missing)}`)
  records.push({ name: "context missing session", status: missing.status, body: missing.body })
  return records
}

async function recordSessionBackground(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof toolsModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_background_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session background fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const idle = await exchange(`/api/session/${id}/background`, "POST")
  assert.equal(idle.status, 204, `background idle: ${JSON.stringify(idle)}`)
  records.push({ name: "background idle noop", status: idle.status, body: null })

  const missing = await exchange(`/api/session/ses_missing_fixture/background`, "POST")
  assert.equal(missing.status, 404, `background missing: ${JSON.stringify(missing)}`)
  records.push({ name: "background missing session", status: missing.status, body: missing.body })
  return records
}

async function recordSessionGenerate(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_generate_fixture"
  const created = (await api("/api/session", "POST", {
    id,
    title: "Session generate fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })) as { tokens: { input: number }; cost: number }
  fixture.release()
  const generated = (await api(`/api/session/${id}/generate`, "POST", {
    prompt: "Say the fixture answer.",
  })) as { text: string; tokens: { input: number; output: number }; cost: number }
  assert.equal(generated.text, fixture.answer)
  assert.ok(generated.tokens.input > 0, "generate tokens missing")
  records.push({
    name: "generate text",
    status: 200,
    body: { textMatches: generated.text === fixture.answer, hasTokens: generated.tokens.input > 0 && generated.tokens.output > 0, cost: generated.cost },
  })

  const after = (await api(`/api/session/${id}`)) as { tokens: { input: number }; cost: number }
  assert.ok(after.tokens.input >= created.tokens.input + generated.tokens.input, "generate usage not counted")
  const messages = (await api(`/api/session/${id}/message`)) as { type: string }[]
  assert.equal(messages.length, 0, `generate must not mutate history: ${JSON.stringify(messages)}`)
  records.push({ name: "generate does not mutate history", status: 200, body: { messages: messages.length } })

  const missing = await exchange(`/api/session/ses_missing_fixture/generate`, "POST", { prompt: "hi" })
  assert.equal(missing.status, 404, `missing session: ${JSON.stringify(missing)}`)
  records.push({ name: "generate missing session", status: missing.status, body: missing.body })
  return records
}

async function recordSessionSwitch(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_switch_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session switch fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const agent = await exchange(`/api/session/${id}/agent`, "POST", { agent: "plan" })
  assert.equal(agent.status, 204, `switch agent: ${JSON.stringify(agent)}`)
  const afterAgent = (await api(`/api/session/${id}`)) as { agent?: string }
  assert.equal(afterAgent.agent, "plan", "agent switch not persisted")
  records.push({ name: "switch agent", status: agent.status, body: { agent: afterAgent.agent } })

  const agentAgain = await exchange(`/api/session/${id}/agent`, "POST", { agent: "plan" })
  assert.equal(agentAgain.status, 204, `re-switch agent: ${JSON.stringify(agentAgain)}`)
  records.push({ name: "switch agent again noop", status: agentAgain.status, body: null })

  const model = await exchange(`/api/session/${id}/model`, "POST", {
    model: { id: "fixture-model-2", providerID: fixture.model.providerID },
  })
  assert.equal(model.status, 204, `switch model: ${JSON.stringify(model)}`)
  const afterModel = (await api(`/api/session/${id}`)) as { model?: { id: string } }
  assert.equal(afterModel.model?.id, "fixture-model-2", "model switch not persisted")
  records.push({ name: "switch model", status: model.status, body: { model: afterModel.model?.id } })

  const patch = await exchange(`/api/session/${id}`, "PATCH", {
    title: "Renamed by probe",
    metadata: { probe: true },
    archived: true,
  })
  assert.equal(patch.status, 204, `patch update: ${JSON.stringify(patch)}`)
  const afterPatch = (await api(`/api/session/${id}`)) as {
    title?: string
    metadata?: Record<string, unknown>
    time?: { archived?: number }
  }
  assert.equal(afterPatch.title, "Renamed by probe", "title patch not persisted")
  assert.equal(afterPatch.metadata?.probe, true, "metadata patch not persisted")
  assert.ok(afterPatch.time?.archived, "archive not persisted")
  records.push({
    name: "session update",
    status: patch.status,
    body: { title: afterPatch.title, metadata: afterPatch.metadata, archived: Boolean(afterPatch.time?.archived) },
  })

  const unarchive = await exchange(`/api/session/${id}`, "PATCH", { archived: false })
  assert.equal(unarchive.status, 204, `unarchive: ${JSON.stringify(unarchive)}`)
  const afterUnarchive = (await api(`/api/session/${id}`)) as { time?: { archived?: number } }
  assert.equal(afterUnarchive.time?.archived, undefined, "unarchive not persisted")
  records.push({ name: "session unarchive", status: unarchive.status, body: { archived: Boolean(afterUnarchive.time?.archived) } })

  const missingAgent = await exchange(`/api/session/ses_missing_fixture/agent`, "POST", { agent: "plan" })
  assert.equal(missingAgent.status, 404, `missing agent: ${JSON.stringify(missingAgent)}`)
  records.push({ name: "switch missing session", status: missingAgent.status, body: missingAgent.body })

  const missingUpdate = await exchange(`/api/session/ses_missing_fixture`, "PATCH", { title: "x" })
  assert.equal(missingUpdate.status, 404, `missing update: ${JSON.stringify(missingUpdate)}`)
  records.push({ name: "update missing session", status: missingUpdate.status, body: missingUpdate.body })
  return records
}

async function recordSessionRemove(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_remove_fixture"
  const child = "ses_remove_child"
  await api("/api/session", "POST", {
    id,
    title: "Session remove fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api("/api/session", "POST", {
    id: child,
    parentID: id,
    title: "Child fixture",
    agent: "build",
    model: fixture.model,
  })

  const removed = await exchange(`/api/session/${id}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "session remove", status: removed.status, body: null })

  const gone = await exchange(`/api/session/${id}`)
  assert.equal(gone.status, 404, `parent still readable: ${JSON.stringify(gone)}`)
  records.push({ name: "session gone", status: gone.status, body: gone.body })

  const childGone = await exchange(`/api/session/${child}`)
  assert.equal(childGone.status, 404, `child still readable: ${JSON.stringify(childGone)}`)
  records.push({ name: "child gone", status: childGone.status, body: childGone.body })

  const missing = await exchange(`/api/session/ses_missing_fixture`, "DELETE")
  assert.equal(missing.status, 404, `missing remove: ${JSON.stringify(missing)}`)
  records.push({ name: "remove missing session", status: missing.status, body: missing.body })
  return records
}

async function recordSessionMove(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_move_fixture"
  const child = "ses_move_child"
  const destination = path.join(root, "destination")
  await mkdir(destination, { recursive: true })
  await api("/api/session", "POST", {
    id,
    title: "Session move fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api("/api/session", "POST", {
    id: child,
    parentID: id,
    title: "Move child fixture",
    agent: "build",
    model: fixture.model,
  })

  const moved = await exchange(`/api/session/${id}/move`, "POST", { directory: destination })
  assert.equal(moved.status, 204, `move: ${JSON.stringify(moved)}`)
  const after = (await api(`/api/session/${id}`)) as { location: { directory: string } }
  const childAfter = (await api(`/api/session/${child}`)) as { location: { directory: string } }
  assert.equal(after.location.directory, destination, "move not persisted")
  assert.equal(childAfter.location.directory, destination, "child move not persisted")
  records.push({
    name: "session move idle",
    status: moved.status,
    body: { directory: after.location.directory === destination, child: childAfter.location.directory === destination },
  })

  const missingDir = await exchange(`/api/session/${id}/move`, "POST", {
    directory: path.join(root, "no-such-dir"),
  })
  assert.equal(missingDir.status, 400, `move missing dir: ${JSON.stringify(missingDir)}`)
  records.push({ name: "move missing directory", status: missingDir.status, body: missingDir.body })

  const missing = await exchange(`/api/session/ses_missing_fixture/move`, "POST", { directory: destination })
  assert.equal(missing.status, 404, `missing move: ${JSON.stringify(missing)}`)
  records.push({ name: "move missing session", status: missing.status, body: missing.body })
  return records
}

async function recordSessionCompact(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_compact_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session compact fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const first = await exchange(`/api/session/${id}/compact`, "POST", { id: "msg_compact_fixed" })
  assert.equal(first.status, 200, `compact admit: ${JSON.stringify(first)}`)
  const firstBody = first.body?.data as { id: string; type: string; delivery: string; payload: unknown }
  assert.equal(firstBody.id, "msg_compact_fixed")
  assert.equal(firstBody.type, "compaction")
  records.push({
    name: "compact admitted",
    status: first.status,
    body: { id: firstBody.id, type: firstBody.type, delivery: firstBody.delivery, payload: firstBody.payload },
  })

  // The wake consumes the control immediately on both servers now
  // (manual compaction run), so a same-id retry reconciles against the
  // delivered message and conflicts — verified identical on TS and Rust.
  const again = await exchange(`/api/session/${id}/compact`, "POST", { id: "msg_compact_fixed" })
  assert.equal(again.status, 409, `compact retry: ${JSON.stringify(again)}`)
  records.push({ name: "compact retry same id", status: again.status, body: again.body })

  const other = await exchange(`/api/session/${id}/compact`, "POST", { id: "msg_compact_other" })
  assert.equal(other.status, 200, `compact second id: ${JSON.stringify(other)}`)
  const otherBody = other.body?.data as { id: string }
  assert.equal(otherBody.id, "msg_compact_other", "consumed compaction frees a new id")
  records.push({ name: "compact pending wins", status: other.status, body: { id: otherBody.id } })

  const badId = await exchange(`/api/session/${id}/compact`, "POST", { id: "ses_compact_fixture" })
  assert.equal(badId.status, 400, `compact bad id: ${JSON.stringify(badId)}`)
  records.push({ name: "compact bad id prefix", status: badId.status, body: badId.body })

  const missing = await exchange(`/api/session/ses_missing_fixture/compact`, "POST", {})
  assert.equal(missing.status, 404, `missing compact: ${JSON.stringify(missing)}`)
  records.push({ name: "compact missing session", status: missing.status, body: missing.body })
  return records
}

async function recordSessionList(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const ids = ["ses_list_a", "ses_list_b", "ses_list_c"]
  const titles = ["Alpha one", "Beta two", "Alpha three"]
  for (let i = 0; i < ids.length; i++) {
    await api("/api/session", "POST", {
      id: ids[i],
      title: titles[i],
      agent: "build",
      location: { directory: root },
      model: fixture.model,
    })
  }
  await api(`/api/session/${ids[2]}`, "PATCH", { archived: true })

  // `session.list` is the one endpoint whose success body is not wrapped in `data`
  // on either server: TS returns SessionsResponse at the root and the preview mirrors it.
  const listApi = async (route: string) => {
    const reply = await exchange(route)
    assert.ok(reply.status >= 200 && reply.status < 300, `GET ${route}: ${JSON.stringify(reply)}`)
    return reply.body as { data: { id: string }[]; cursor: { previous?: string; next?: string } }
  }
  const unwrapList = listApi
  const all = await listApi("/api/session?order=asc&limit=10")
  const allIds = all.data.map((s) => s.id)
  assert.deepEqual(allIds, ids, `asc order: ${allIds.join(",")}`)
  assert.ok(all.cursor.previous && all.cursor.next, "cursors missing")
  records.push({ name: "list asc", status: 200, body: { ids: allIds, hasPrevious: Boolean(all.cursor.previous), hasNext: Boolean(all.cursor.next) } })

  const page1 = await listApi("/api/session?order=asc&limit=2")
  assert.deepEqual(page1.data.map((s) => s.id), ids.slice(0, 2))
  assert.ok(page1.cursor.next, "next cursor missing")
  const page2 = await listApi(`/api/session?cursor=${page1.cursor.next}`)
  assert.deepEqual(page2.data.map((s) => s.id), [ids[2]], `page2: ${page2.data.map((s) => s.id).join(",")}`)
  records.push({ name: "list cursor next", status: 200, body: { page1: page1.data.map((s) => s.id), page2: page2.data.map((s) => s.id) } })

  const back = await listApi(`/api/session?cursor=${page2.cursor.previous}`)
  assert.deepEqual(back.data.map((s) => s.id), ids.slice(0, 2), `previous page: ${back.data.map((s) => s.id).join(",")}`)
  records.push({ name: "list cursor previous", status: 200, body: { ids: back.data.map((s) => s.id) } })

  const search = await listApi("/api/session?search=alpha")
  assert.deepEqual(search.data.map((s) => s.id).sort(), [ids[0], ids[2]], "search filter")
  records.push({ name: "list search", status: 200, body: { ids: search.data.map((s) => s.id).sort() } })

  const archivedOnly = await listApi("/api/session?archived=true")
  assert.deepEqual(archivedOnly.data.map((s) => s.id), [ids[2]])
  records.push({ name: "list archived", status: 200, body: { ids: archivedOnly.data.map((s) => s.id) } })

  const roots = await listApi("/api/session?parentID=null")
  assert.equal(roots.data.length, 3, "root filter")
  records.push({ name: "list roots", status: 200, body: { count: roots.data.length } })

  const byDirectory = await listApi(`/api/session?directory=${encodeURIComponent(root)}`)
  assert.equal(byDirectory.data.length, 3, "directory filter")
  records.push({ name: "list directory", status: 200, body: { count: byDirectory.data.length } })

  const badCursor = await exchange("/api/session?cursor=not-a-cursor")
  assert.equal(badCursor.status, 400, `bad cursor: ${JSON.stringify(badCursor)}`)
  records.push({ name: "list bad cursor", status: badCursor.status, body: badCursor.body })

  const badLimit = await exchange("/api/session?limit=0")
  assert.equal(badLimit.status, 400, `bad limit: ${JSON.stringify(badLimit)}`)
  records.push({ name: "list bad limit", status: badLimit.status, body: badLimit.body })
  return records
}

async function recordSessionFork(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_fork_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Fork fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  fixture.release()
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_fork_first", text: "First prompt." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const parentMessages = (await api(`/api/session/${id}/message`)) as { id: string; type: string }[]
  assert.ok(parentMessages.length >= 2, `parent history: ${JSON.stringify(parentMessages)}`)
  const firstId = parentMessages.find((m) => m.type === "user")!.id

  const forkedReply = await exchange(`/api/session/${id}/fork`, "POST", {})
  assert.equal(forkedReply.status, 200, `fork: ${JSON.stringify(forkedReply)}`)
  const forked = forkedReply.body?.data as {
    id: string
    title?: string
    fork?: { sessionID: string; boundary: { type: string; messageID: string } }
    parentID?: string
  }
  assert.ok(forked.id.startsWith("ses_") && forked.id !== id, `fork id: ${forked.id}`)
  assert.equal(forked.title, "Fork fixture (fork #1)", `fork title: ${forked.title}`)
  assert.equal(forked.parentID, undefined, "fork parentID")
  assert.equal(forked.fork?.sessionID, id)
  const forkMessages = (await api(`/api/session/${forked.id}/message`)) as { id: string; type: string }[]
  assert.equal(forkMessages.length, parentMessages.length, "fork must copy full history")
  assert.ok(forkMessages.every((m) => !parentMessages.some((p) => p.id === m.id)), "fork ids must differ")
  records.push({
    name: "fork full",
    status: forkedReply.status,
    body: { title: forked.title, boundaryType: forked.fork?.boundary.type, copied: forkMessages.length, parent: parentMessages.length },
  })

  const beforeReply = await exchange(`/api/session/${id}/fork`, "POST", { before: firstId })
  assert.equal(beforeReply.status, 200, `fork before: ${JSON.stringify(beforeReply)}`)
  const beforeFork = beforeReply.body?.data as { id: string; fork?: { boundary: { type: string } } }
  const beforeMessages = (await api(`/api/session/${beforeFork.id}/message`)) as { type: string }[]
  assert.equal(beforeFork.fork?.boundary.type, "before")
  assert.equal(beforeMessages.length, 0, "fork before first message must be empty")
  records.push({ name: "fork before first", status: beforeReply.status, body: { copied: beforeMessages.length } })

  const missingMessage = await exchange(`/api/session/${id}/fork`, "POST", { before: "msg_missing_fixture" })
  assert.equal(missingMessage.status, 404, `fork missing message: ${JSON.stringify(missingMessage)}`)
  records.push({ name: "fork missing message", status: missingMessage.status, body: missingMessage.body })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/fork`, "POST", {})
  assert.equal(missingSession.status, 404, `fork missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "fork missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordSessionDiff(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_diff_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session diff fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  fixture.release()
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_diff_first", text: "First prompt." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { id: string; type: string }[]
  const userID = messages.find((m) => m.type === "user")!.id
  const assistantID = messages.find((m) => m.type === "assistant")!.id

  const diff = await exchange(`/api/session/${id}/diff`)
  assert.equal(diff.status, 200, `diff: ${JSON.stringify(diff)}`)
  const diffData = diff.body?.data as unknown[]
  assert.ok(Array.isArray(diffData), `diff shape: ${JSON.stringify(diff.body)}`)
  records.push({ name: "session diff empty without snapshots", status: diff.status, body: { count: diffData.length } })

  const notUser = await exchange(`/api/session/${id}/diff?from=${assistantID}`)
  assert.equal(notUser.status, 400, `diff not user: ${JSON.stringify(notUser)}`)
  const notUserBody = notUser.body as { _tag: string; message: string; field: string }
  assert.equal(notUserBody.message, `Message ${assistantID} is not a user message`)
  records.push({ name: "diff from not user", status: notUser.status, body: { _tag: notUserBody._tag, field: notUserBody.field, message: "Message <assistant> is not a user message" } })

  const missing = await exchange(`/api/session/${id}/diff?from=msg_missing_fixture`)
  assert.equal(missing.status, 404, `diff missing: ${JSON.stringify(missing)}`)
  records.push({ name: "diff missing message", status: missing.status, body: missing.body })

  const precedes = await exchange(`/api/session/${id}/diff?from=${userID}&to=${userID}`)
  // from == to is a valid single-turn range; use a later anchor instead below.
  assert.equal(precedes.status, 200, `diff same turn: ${JSON.stringify(precedes)}`)
  records.push({ name: "diff same turn", status: precedes.status, body: { count: (precedes.body?.data as unknown[])?.length ?? -1 } })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/diff`)
  assert.equal(missingSession.status, 404, `diff missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "diff missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordSessionLog(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const readLog = async (route: string) => {
    const response = await fetch(new URL(route, origin), {
      headers: { authorization: `Basic ${btoa(`opencode:${password}`)}` },
      signal: AbortSignal.timeout(10_000),
    })
    const text = await response.text()
    const frames = text
      .split("\n\n")
      .map((frame) => frame.trim())
      .filter((frame) => frame.startsWith("data:"))
      .map((frame) => JSON.parse(frame.slice(5).trim()) as { type: string; seq?: number })
    return { status: response.status, frames }
  }
  const id = "ses_log_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session log fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const log = await readLog(`/api/experimental/session/${id}/log`)
  assert.equal(log.status, 200, `log: ${log.status}`)
  const synced = log.frames.filter((f) => f.type === "log.synced")
  assert.equal(synced.length, 1, `synced markers: ${JSON.stringify(log.frames)}`)
  const replayed = log.frames.filter((f) => f.type !== "log.synced").length
  records.push({ name: "log synced marker", status: log.status, body: { synced: synced.length, syncedSeq: synced[0]?.seq ?? null, replayed } })

  const after = await readLog(`/api/experimental/session/${id}/log?after=999999`)
  assert.equal(after.status, 200, `log after: ${after.status}`)
  const afterSynced = after.frames.filter((f) => f.type === "log.synced")
  assert.equal(afterSynced.length, 1)
  records.push({ name: "log after beyond end", status: after.status, body: { synced: afterSynced.length, replayed: after.frames.filter((f) => f.type !== "log.synced").length } })

  const missing = await exchange(`/api/experimental/session/ses_missing_fixture/log`)
  assert.equal(missing.status, 404, `log missing: ${JSON.stringify(missing)}`)
  records.push({ name: "log missing session", status: missing.status, body: missing.body })
  return records
}

async function recordSessionViewEnv(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_view_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session view fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  fixture.release()
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_view_first", text: "First prompt." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const settled = (await api(`/api/session/${id}`)) as {
    time: { idle?: number; viewed?: number }
  }
  const idle = settled.time.idle
  assert.ok(idle, `idle missing: ${JSON.stringify(settled.time)}`)

  const viewed = await exchange(`/api/session/${id}/view`, "POST", { idle })
  assert.equal(viewed.status, 204, `view: ${JSON.stringify(viewed)}`)
  const afterView = (await api(`/api/session/${id}`)) as { time: { viewed?: number } }
  assert.equal(afterView.time.viewed, idle, "viewed watermark not persisted")
  records.push({ name: "view marks idle", status: viewed.status, body: { viewedMatches: afterView.time.viewed === idle } })

  const ahead = await exchange(`/api/session/${id}/view`, "POST", { idle: idle + 60_000 })
  assert.equal(ahead.status, 204, `view ahead: ${JSON.stringify(ahead)}`)
  const afterAhead = (await api(`/api/session/${id}`)) as { time: { viewed?: number } }
  assert.equal(afterAhead.time.viewed, idle, "future view must not advance")
  records.push({ name: "view future noop", status: ahead.status, body: { stillMatches: afterAhead.time.viewed === idle } })

  const env = await exchange(`/api/session/${id}/environment`, "PUT", { variables: { MARKER: "from-env" } })
  assert.equal(env.status, 204, `environment: ${JSON.stringify(env)}`)
  records.push({ name: "environment set", status: env.status, body: null })

  const missingView = await exchange(`/api/session/ses_missing_fixture/view`, "POST", { idle })
  assert.equal(missingView.status, 404, `missing view: ${JSON.stringify(missingView)}`)
  records.push({ name: "view missing session", status: missingView.status, body: missingView.body })

  const missingEnv = await exchange(`/api/session/ses_missing_fixture/environment`, "PUT", { variables: {} })
  assert.equal(missingEnv.status, 404, `missing env: ${JSON.stringify(missingEnv)}`)
  records.push({ name: "environment missing session", status: missingEnv.status, body: missingEnv.body })
  return records
}

async function recordSessionTransfer(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_transfer_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Transfer fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  fixture.release()
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_transfer_first", text: "Transfer prompt." })
  await api(`/api/experimental/session/${id}/wait`, "POST")

  const exported = (await api(`/api/experimental/session/${id}/export`)) as {
    info: { id: string; title?: string }
    messages: { id: string; type: string }[]
  }
  assert.equal(exported.info.id, id)
  assert.ok(exported.messages.length >= 2, `export messages: ${exported.messages.length}`)
  records.push({ name: "export settled", status: 200, body: { id: exported.info.id, count: exported.messages.length, types: exported.messages.map((m) => m.type) } })

  const sanitized = (await api(`/api/experimental/session/${id}/export?sanitize=true`)) as {
    info: { title?: string; location: { directory: string } }
    messages: { type: string; text?: string; content?: { type: string; text?: string }[] }[]
  }
  assert.ok(sanitized.info.title?.startsWith("[redacted:session-title:"), `sanitized title: ${sanitized.info.title}`)
  const userText = sanitized.messages.find((m) => m.type === "user")?.text ?? ""
  assert.ok(userText.startsWith("[redacted:text:"), `sanitized user text: ${userText}`)
  records.push({ name: "export sanitize", status: 200, body: { title: sanitized.info.title, directory: sanitized.info.location.directory, userText } })

  const missingExport = await exchange(`/api/experimental/session/ses_missing_fixture/export`)
  assert.equal(missingExport.status, 404, `missing export: ${JSON.stringify(missingExport)}`)
  records.push({ name: "export missing session", status: missingExport.status, body: missingExport.body })

  // Import a fresh copy under a new session id (message ids rewritten).
  const importedID = "ses_transfer_imported"
  const rewritten = {
    info: { ...exported.info, id: importedID },
    messages: exported.messages.map((m, index) => ({ ...m, id: `msg_imported_${index}` })),
  }
  void rewritten
  const importedReply = await exchange(`/api/experimental/session/import`, "POST", rewritten)
  assert.equal(importedReply.status, 200, `import: ${JSON.stringify(importedReply)}`)
  const imported = importedReply.body?.data as { id: string }
  assert.equal(imported.id, importedID)
  const importedMessages = (await api(`/api/session/${importedID}/message`)) as { type: string }[]
  assert.equal(importedMessages.length, exported.messages.length, "import must copy settled messages")
  records.push({ name: "import copied", status: importedReply.status, body: { id: imported.id, count: importedMessages.length } })

  const conflictSession = await exchange(`/api/experimental/session/import`, "POST", rewritten)
  assert.equal(conflictSession.status, 409, `import conflict session: ${JSON.stringify(conflictSession)}`)
  records.push({ name: "import session conflict", status: conflictSession.status, body: conflictSession.body })

  const conflictMessages = await exchange(`/api/experimental/session/import`, "POST", {
    info: { ...exported.info, id: "ses_transfer_imported2" },
    messages: exported.messages,
  })
  assert.equal(conflictMessages.status, 409, `import conflict messages: ${JSON.stringify(conflictMessages)}`)
  records.push({ name: "import message conflict", status: conflictMessages.status, body: conflictMessages.body })
  return records
}

async function recordSessionInstructions(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_instructions_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session instructions fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const base = `/api/experimental/session/${id}/instructions/entries`

  const put1 = await exchange(`${base}/style`, "PUT", { value: { tone: "terse" } })
  assert.equal(put1.status, 204, `put1: ${JSON.stringify(put1)}`)
  records.push({ name: "instruction put", status: put1.status, body: null })

  const put2 = await exchange(`${base}/rules.v2`, "PUT", { value: "be kind" })
  assert.equal(put2.status, 204, `put2: ${JSON.stringify(put2)}`)

  const list1 = (await api(base)) as { key: string; value: unknown }[]
  assert.deepEqual(list1.map((e) => e.key), ["rules.v2", "style"], `list order: ${JSON.stringify(list1)}`)
  records.push({ name: "instruction list ordered", status: 200, body: list1 })

  const putSame = await exchange(`${base}/style`, "PUT", { value: { tone: "terse" } })
  assert.equal(putSame.status, 204, `put same: ${JSON.stringify(putSame)}`)
  records.push({ name: "instruction put same noop", status: putSame.status, body: null })

  const removed = await exchange(`${base}/style`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "instruction remove", status: removed.status, body: null })

  const list2 = (await api(base)) as { key: string }[]
  assert.deepEqual(list2.map((e) => e.key), ["rules.v2"])
  records.push({ name: "instruction list after remove", status: 200, body: { keys: list2.map((e) => e.key) } })

  const revived = await exchange(`${base}/style`, "PUT", { value: "new style" })
  assert.equal(revived.status, 204, `revive: ${JSON.stringify(revived)}`)
  const list3 = (await api(base)) as { key: string; value: unknown }[]
  assert.deepEqual(list3.map((e) => e.key), ["rules.v2", "style"])
  assert.equal(list3.find((e) => e.key === "style")?.value, "new style")
  records.push({ name: "instruction revive", status: revived.status, body: list3 })

  const badKey = await exchange(`${base}/Bad_Key`, "PUT", { value: 1 })
  assert.equal(badKey.status, 400, `bad key: ${JSON.stringify(badKey)}`)
  records.push({ name: "instruction bad key", status: badKey.status, body: badKey.body })

  const missing = await exchange(`/api/experimental/session/ses_missing_fixture/instructions/entries`)
  assert.equal(missing.status, 404, `missing list: ${JSON.stringify(missing)}`)
  records.push({ name: "instruction missing session", status: missing.status, body: missing.body })
  return records
}

async function recordGenerateText(origin: string, _root: string, password: string, fixture: ReturnType<typeof gatedModel>) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  fixture.release()

  // TS resolves the explicit model against its full catalog: the fixture
  // provider exists only in this preview's inline config, so TS answers
  // ModelNotFoundError while Rust generates. Record shapes for those, then
  // assert the shared unknown-model outcome below.
  const explicit = await exchange("/api/experimental/generate/text", "POST", {
    prompt: "Say the fixture answer.",
    model: fixture.model,
  })
  records.push({ name: "generate text explicit model", status: explicit.status, body: { tag: explicit.body?._tag ?? null, text: explicit.body?.data?.text ?? null } })

  const byDefault = await exchange("/api/experimental/generate/text", "POST", { prompt: "Say the fixture answer." })
  records.push({ name: "generate text default model", status: byDefault.status, body: { tag: byDefault.body?._tag ?? null, text: byDefault.body?.data?.text ?? null } })

  const legacy = await exchange("/api/experimental/generate", "POST", {
    prompt: "Say the fixture answer.",
    model: fixture.model,
  })
  records.push({ name: "generate text legacy alias", status: legacy.status, body: { tag: legacy.body?._tag ?? null, text: legacy.body?.data?.text ?? null } })

  const missing = await exchange("/api/experimental/generate/text", "POST", {
    prompt: "hi",
    model: { providerID: "nope-provider", id: "nope-model" },
  })
  assert.equal(missing.status, 404, `missing model: ${JSON.stringify(missing)}`)
  records.push({ name: "generate text missing model", status: missing.status, body: missing.body })
  return records
}

async function recordProjectUpdate(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const normalizeTimes = (value: unknown): unknown =>
    JSON.parse(
      JSON.stringify(value, (key, item) => {
        if (["created", "updated", "active"].includes(key) && Number.isSafeInteger(item)) return "$TIME"
        if (key === "id" && typeof item === "string" && /^[0-9a-f]{40}$/.test(item)) return "$ID"
        return item
      }),
    )
  const plain = path.join(root, "plain project")
  await mkdir(plain, { recursive: true })
  const boot = await exchange(`/api/location?location[directory]=${encodeURIComponent(plain)}`)
  assert.equal(boot.status, 200, `location boot: ${JSON.stringify(boot)}`)
  const projectsReply = await exchange("/api/project")
  assert.equal(projectsReply.status, 200, `project list: ${JSON.stringify(projectsReply)}`)
  const projects = projectsReply.body as { id: string; canonical: string }[]
  const project = projects.find((entry) => entry.canonical === plain)
  assert.ok(project, `project row missing: ${JSON.stringify(projectsReply.body)}`)
  const id = project.id
  const summary = (body: { id?: string; canonical?: string; name?: string | null; icon?: unknown; commands?: unknown; sandboxes?: unknown } | null) => ({
    idIsProject: body?.id === id,
    canonical: body?.canonical ?? null,
    name: body?.name ?? null,
    icon: body?.icon ?? null,
    commands: body?.commands ?? null,
    sandboxes: body?.sandboxes ?? null,
  })

  const patched = await exchange(`/api/project/${id}`, "PATCH", {
    name: "Fixture Project",
    icon: { override: "https://fixture.invalid/icon.png", color: "#112233" },
    commands: { start: "printf fixture-start" },
  })
  assert.equal(patched.status, 200, `patch: ${JSON.stringify(patched)}`)
  records.push({ name: "project update patch", status: patched.status, body: summary(patched.body) })

  const clearedName = await exchange(`/api/project/${id}`, "PATCH", { name: "" })
  assert.equal(clearedName.status, 200, `clear name: ${JSON.stringify(clearedName)}`)
  records.push({ name: "project update clear name", status: clearedName.status, body: summary(clearedName.body) })

  const clearedAll = await exchange(`/api/project/${id}`, "PATCH", { icon: { override: "", color: "" }, commands: { start: "" } })
  assert.equal(clearedAll.status, 200, `clear icon commands: ${JSON.stringify(clearedAll)}`)
  records.push({ name: "project update clear icon commands", status: clearedAll.status, body: summary(clearedAll.body) })

  const canonical = await exchange(`/api/project/${id}`, "PATCH", { canonical: plain })
  assert.equal(canonical.status, 200, `canonical same: ${JSON.stringify(canonical)}`)
  records.push({ name: "project update canonical same", status: canonical.status, body: summary(canonical.body) })

  const relative = await exchange(`/api/project/${id}`, "PATCH", { canonical: "relative/dir" })
  assert.equal(relative.status, 500, `canonical relative: ${JSON.stringify(relative)}`)
  const relativeBody = relative.body as { _tag?: string; message?: string; ref?: string }
  records.push({
    name: "project update canonical relative",
    status: relative.status,
    body: { tag: relativeBody._tag ?? null, message: relativeBody.message ?? null, refIsErr: typeof relativeBody.ref === "string" && relativeBody.ref.startsWith("err_") },
  })

  const unknown = await exchange("/api/project/nope-project", "PATCH", { name: "x" })
  assert.equal(unknown.status, 404, `unknown: ${JSON.stringify(unknown)}`)
  records.push({ name: "project update unknown", status: unknown.status, body: unknown.body })

  const empty = await exchange(`/api/project/${id}`, "PATCH", {})
  assert.equal(empty.status, 200, `empty patch: ${JSON.stringify(empty)}`)
  records.push({ name: "project update empty", status: empty.status, body: summary(empty.body) })

  const deleted = await exchange(`/api/project/${id}?location[directory]=${encodeURIComponent(path.join(root, "missing-dir"))}`, "PATCH", { name: "x" })
  assert.equal(deleted.status, 200, `deleted location patch: ${JSON.stringify(deleted)}`)
  records.push({ name: "project update deleted location", status: deleted.status, body: normalizeTimes(deleted.body) })

  const list = await exchange("/api/project")
  assert.equal(list.status, 200, `list after: ${JSON.stringify(list)}`)
  const after = (list.body as { id: string }[]).find((entry) => entry.id === id)
  records.push({ name: "project list after", status: list.status, body: summary(after ?? null) })
  return records
}

async function recordConfigUpdate(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)

  const patched = await exchange("/api/experimental/config", "PATCH", {
    shell: "/bin/fixture-shell",
    agents: { build: { model: "fixture-provider/fixture-model" } },
    experimental: { mcp_apps: true },
  })
  assert.equal(patched.status, 204, `patch: ${JSON.stringify(patched)}`)
  records.push({ name: "config update patch", status: patched.status, body: null })

  // Both servers write the highest-precedence global document on disk; the
  // preview does not reload its in-memory entries, so verify the file itself.
  const { readFile } = await import("node:fs/promises")
  const readGlobal = async () => {
    for (const name of ["opencode.jsonc", "opencode.json"]) {
      try {
        const text = await readFile(path.join(root, "config", "opencode", name), "utf8")
        return JSON.parse(text.replace(/\/\/.*$/gm, "")) as {
          shell?: string
          agents?: Record<string, { model?: unknown }>
          experimental?: { mcp_apps?: boolean }
        }
      } catch {}
    }
    return undefined
  }
  const global = await readGlobal()
  assert.ok(global?.shell === "/bin/fixture-shell", `global doc not patched: ${JSON.stringify(global)}`)
  const agentModel = global.agents?.build?.model
  assert.ok(agentModel !== undefined, `agent model missing: ${JSON.stringify(global)}`)
  records.push({
    name: "config update applied",
    status: 200,
    body: { shell: global.shell, model: agentModel, mcpApps: global.experimental?.mcp_apps ?? null },
  })

  const cleared = await exchange("/api/experimental/config", "PATCH", { shell: null })
  assert.equal(cleared.status, 204, `clear shell: ${JSON.stringify(cleared)}`)
  const afterClear = await readGlobal()
  assert.equal((afterClear as { shell?: string } | undefined)?.shell, undefined, "shell clear did not apply")
  records.push({ name: "config update clear shell", status: cleared.status, body: { shellCleared: true } })
  return records
}

async function recordJobGroup(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_job_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Job group fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const listed = await exchange("/api/experimental/job")
  assert.equal(listed.status, 200, `list: ${JSON.stringify(listed)}`)
  const jobs = listed.body?.data as unknown[]
  assert.ok(Array.isArray(jobs) && jobs.length === 0, `jobs: ${JSON.stringify(listed.body)}`)
  records.push({ name: "job list empty", status: listed.status, body: { count: jobs.length } })

  const filtered = await exchange(`/api/experimental/job?sessionID=${id}&kind=shell&status=running`)
  assert.equal(filtered.status, 200, `filtered: ${JSON.stringify(filtered)}`)
  records.push({ name: "job list filtered", status: filtered.status, body: { count: (filtered.body?.data as unknown[])?.length ?? -1 } })

  const descendants = await exchange(`/api/experimental/job?sessionID=${id}&descendants=true`)
  assert.equal(descendants.status, 200, `descendants: ${JSON.stringify(descendants)}`)
  records.push({ name: "job list descendants", status: descendants.status, body: { count: (descendants.body?.data as unknown[])?.length ?? -1 } })

  const cancelled = await exchange("/api/experimental/job/no-such-job/cancel", "POST")
  assert.equal(cancelled.status, 204, `cancel: ${JSON.stringify(cancelled)}`)
  records.push({ name: "job cancel missing noop", status: cancelled.status, body: null })

  const missingSession = await exchange("/api/experimental/job?sessionID=ses_missing_fixture")
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "job list missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordSecretMigration(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)

  const migration = await exchange("/api/experimental/migration/v1")
  assert.equal(migration.status, 200, `migration: ${JSON.stringify(migration)}`)
  records.push({ name: "migration v1 status", status: migration.status, body: migration.body })

  // With OPENCODE_FLAGS=env_secrets (set by the harness for this mode) routes
  // work; without the flag every route is Forbidden. Probe the denied shape
  // only when the first list is forbidden.
  const denied = await exchange("/api/experimental/secret")
  if (denied.status === 403) {
    records.push({ name: "secret disabled forbidden", status: denied.status, body: denied.body })
  } else {
    assert.equal(denied.status, 200, `secret list enabled: ${JSON.stringify(denied)}`)
    records.push({ name: "secret list enabled empty", status: denied.status, body: { count: (denied.body?.data as unknown[])?.length ?? -1 } })
  }

  const setDenied = await exchange("/api/experimental/secret", "PUT", { name: "MY_KEY", value: "first-value", scope: "global" })
  if (setDenied.status === 403) {
    records.push({ name: "secret set disabled", status: setDenied.status, body: setDenied.body })
    return records
  }
  assert.equal(setDenied.status, 200, `secret set enabled: ${JSON.stringify(setDenied)}`)
  const summary = setDenied.body?.data as { id: string; name: string; scope: string }
  assert.ok(summary.id.startsWith("sec_") && summary.name === "MY_KEY" && summary.scope === "global", `summary: ${JSON.stringify(summary)}`)
  records.push({ name: "secret set enabled", status: setDenied.status, body: { idShape: summary.id.startsWith("sec_"), name: summary.name, scope: summary.scope } })

  const listed = await exchange("/api/experimental/secret")
  assert.equal(listed.status, 200, `secret list: ${JSON.stringify(listed)}`)
  const names = (listed.body?.data as { name: string }[]).map((e) => e.name)
  assert.deepEqual(names, ["MY_KEY"])
  records.push({ name: "secret list enabled", status: listed.status, body: { names } })

  const badName = await exchange("/api/experimental/secret", "PUT", { name: "lower", value: "v", scope: "global" })
  assert.equal(badName.status, 400, `bad name: ${JSON.stringify(badName)}`)
  records.push({ name: "secret bad name", status: badName.status, body: badName.body })

  const badScope = await exchange("/api/experimental/secret", "PUT", { name: "MY_KEY", value: "v", scope: "project" })
  assert.equal(badScope.status, 400, `bad scope: ${JSON.stringify(badScope)}`)
  records.push({ name: "secret project without id", status: badScope.status, body: badScope.body })

  const removed = await exchange("/api/experimental/secret?name=MY_KEY&scope=global", "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "secret remove", status: removed.status, body: null })

  const afterRemove = await exchange("/api/experimental/secret")
  assert.equal((afterRemove.body?.data as unknown[])?.length, 0)
  records.push({ name: "secret list after remove", status: afterRemove.status, body: { count: (afterRemove.body?.data as unknown[])?.length ?? -1 } })
  return records
}

async function recordSkillFileWatch(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const locationQuery = `location[directory]=${encodeURIComponent(root)}`

  const manifestResp = await fetch(new URL(`/api/experimental/skill/opencode/file/SKILL.md?${locationQuery}`, origin), {
    headers: { authorization: `Basic ${btoa(`opencode:${password}`)}` },
  })
  const manifestText = await manifestResp.text()
  if (manifestResp.status === 200) {
    assert.ok(!manifestText.startsWith("---"), `manifest frontmatter leaked: ${manifestText.slice(0, 80)}`)
  }
  records.push({
    name: "skill file manifest",
    status: manifestResp.status,
    body: manifestResp.status === 200 ? { hasFrontmatter: manifestText.startsWith("---"), length: manifestText.length } : JSON.parse(manifestText),
  })

  const missingSkill = await exchange(`/api/experimental/skill/nope-skill/file/SKILL.md?${locationQuery}`)
  assert.equal(missingSkill.status, 404, `missing skill: ${JSON.stringify(missingSkill)}`)
  records.push({ name: "skill file missing skill", status: missingSkill.status, body: missingSkill.body })

  const missingFile = await exchange(`/api/experimental/skill/opencode/file/nope.txt?${locationQuery}`)
  assert.ok(missingFile.status >= 400, `missing file: ${JSON.stringify(missingFile)}`)
  records.push({ name: "skill file missing file", status: missingFile.status, body: missingFile.body })

  const watched = path.join(root, "watched.txt")
  await writeFile(watched, "before\n")
  const watch = await exchange(`/api/experimental/fs/watch?${locationQuery}`, "POST", { path: "watched.txt" })
  records.push({ name: "fs watch start", status: watch.status, body: watch.body })

  const watchMissing = await exchange(`/api/experimental/fs/watch?${locationQuery}`, "POST", { path: "nope.txt" })
  records.push({ name: "fs watch missing file", status: watchMissing.status, body: watchMissing.body })

  const unwatch = await exchange(`/api/experimental/fs/watch?${locationQuery}`, "DELETE", { path: "watched.txt" })
  assert.equal(unwatch.status, 204, `unwatch: ${JSON.stringify(unwatch)}`)
  records.push({ name: "fs unwatch", status: unwatch.status, body: null })
  return records
}

async function recordVcsInit(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const { existsSync } = await import("node:fs")
  const plain = path.join(root, "plain-init")
  await mkdir(plain, { recursive: true })

  const unknown = await exchange(`/api/vcs/init?location[directory]=${encodeURIComponent(plain)}&provider=nope`, "POST")
  assert.equal(unknown.status, 400, `unknown provider: ${JSON.stringify(unknown)}`)
  records.push({ name: "vcs init unknown provider", status: unknown.status, body: unknown.body })
  assert.equal(existsSync(path.join(plain, ".git")), false, "unknown provider must not init")

  const inited = await exchange(`/api/vcs/init?location[directory]=${encodeURIComponent(plain)}`, "POST")
  assert.equal(inited.status, 204, `init: ${JSON.stringify(inited)}`)
  records.push({ name: "vcs init git", status: inited.status, body: { gitCreated: existsSync(path.join(plain, ".git")) } })

  const conflict = await exchange(`/api/vcs/init?location[directory]=${encodeURIComponent(plain)}`, "POST")
  assert.equal(conflict.status, 409, `conflict: ${JSON.stringify(conflict)}`)
  records.push({ name: "vcs init conflict", status: conflict.status, body: conflict.body })
  return records
}

async function recordLocationReload(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)

  const plain = await exchange("/api/location/reload", "POST")
  assert.equal(plain.status, 204, `reload: ${JSON.stringify(plain)}`)
  records.push({ name: "location reload", status: plain.status, body: null })

  const scoped = await exchange(`/api/location/reload?location[directory]=${encodeURIComponent(root)}`, "POST")
  assert.equal(scoped.status, 204, `reload scoped: ${JSON.stringify(scoped)}`)
  records.push({ name: "location reload scoped", status: scoped.status, body: null })

  const again = await exchange("/api/location/reload", "POST")
  assert.equal(again.status, 204, `reload again: ${JSON.stringify(again)}`)
  records.push({ name: "location reload again", status: again.status, body: null })
  return records
}

async function recordWebsearch(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const locationQuery = `location[directory]=${encodeURIComponent(root)}`

  const providers = await exchange(`/api/websearch/provider?${locationQuery}`)
  assert.equal(providers.status, 200, `providers: ${JSON.stringify(providers)}`)
  const providerList = providers.body?.data as { id: string; name: string }[]
  records.push({ name: "websearch providers", status: providers.status, body: providerList })

  const required = await exchange(`/api/websearch?${locationQuery}`, "POST", { query: "anything" })
  records.push({ name: "websearch query requires provider", status: required.status, body: required.body })

  const notFound = await exchange(`/api/websearch?${locationQuery}`, "POST", { query: "anything", providerID: "nope-provider" })
  records.push({ name: "websearch query unknown provider", status: notFound.status, body: notFound.body })
  return records
}

async function recordBlobGroup(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const authorization = `Basic ${btoa(`opencode:${password}`)}`
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_blob_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Blob group fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const createdResp = await fetch(new URL(`/api/experimental/blob?name=hello.txt&sessionID=${id}`, origin), {
    method: "POST",
    headers: { authorization, "content-type": "text/plain" },
    body: "hello blob world\n",
  })
  const createdText = await createdResp.text()
  assert.equal(createdResp.status, 200, `create: ${createdResp.status} ${createdText}`)
  const created = JSON.parse(createdText) as {
    data: { id: string; type: string; mime: string; bytes: number; name?: string; sessionID?: string }
  }
  const blobID = created.data.id
  assert.ok(/^blob_[0-9a-f]{12}[0-9A-Za-z]{14}$/.test(blobID), `blob id: ${blobID}`)
  records.push({
    name: "blob create",
    status: createdResp.status,
    body: { idShape: true, type: created.data.type, mime: created.data.mime, bytes: created.data.bytes, name: created.data.name ?? null, sessionID: created.data.sessionID ?? null },
  })

  const got = (await api(`/api/experimental/blob/${blobID}`)) as { id: string; mime: string }
  assert.equal(got.id, blobID)
  records.push({ name: "blob get", status: 200, body: { idMatches: got.id === blobID, mime: got.mime } })

  const contentResp = await fetch(new URL(`/api/experimental/blob/${blobID}/content`, origin), { headers: { authorization } })
  assert.equal(contentResp.status, 200, `content: ${contentResp.status}`)
  const contentText = await contentResp.text()
  assert.equal(contentText, "hello blob world\n")
  records.push({ name: "blob content", status: contentResp.status, body: { text: contentText, etag: contentResp.headers.get("etag")?.replace(blobID, "<blob>") } })

  const rangedResp = await fetch(new URL(`/api/experimental/blob/${blobID}/content`, origin), {
    headers: { authorization, range: "bytes=0-4" },
  })
  assert.equal(rangedResp.status, 206, `ranged: ${rangedResp.status}`)
  assert.equal(await rangedResp.text(), "hello")
  records.push({ name: "blob content range", status: rangedResp.status, body: { text: "hello", contentRange: rangedResp.headers.get("content-range") } })

  const updated = (await api(`/api/experimental/blob/${blobID}`, "PATCH", { name: "renamed.txt" })) as { name?: string }
  assert.equal(updated.name, "renamed.txt")
  records.push({ name: "blob update name", status: 200, body: { name: updated.name } })

  const listed = (await api(`/api/experimental/blob?sessionID=${id}`)) as { id: string }[]
  assert.ok(listed.some((b) => b.id === blobID), `list: ${JSON.stringify(listed)}`)
  records.push({ name: "blob list by session", status: 200, body: { count: listed.length, hasBlob: listed.some((b) => b.id === blobID) } })

  const removed = await exchange(`/api/experimental/blob/${blobID}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "blob remove", status: removed.status, body: null })

  const gone = await exchange(`/api/experimental/blob/${blobID}`)
  assert.equal(gone.status, 404, `gone: ${JSON.stringify(gone)}`)
  const goneBody = gone.body as { _tag: string; blobID: string; message: string }
  assert.equal(goneBody.message, `Blob not found: ${blobID}`)
  records.push({ name: "blob get missing", status: gone.status, body: { _tag: goneBody._tag, blobID: "<blob>", message: "Blob not found: <blob>" } })
  return records
}

async function recordCredentialGroup(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const summarize = (entry: { id: string; integrationID: string; label: string; active: boolean; value: { type: string } }) => ({
    idShape: entry.id.startsWith("cred_") || entry.id === "cred_fixed",
    integrationID: entry.integrationID,
    label: entry.label,
    active: entry.active,
    valueType: entry.value.type,
  })

  const first = await exchange("/api/credential", "POST", {
    id: "cred_fixed",
    integrationID: "fixture-integration",
    label: "Primary",
    value: { type: "key", key: "secret-one" },
  })
  assert.equal(first.status, 200, `create first: ${JSON.stringify(first)}`)
  records.push({ name: "credential create first", status: first.status, body: summarize(first.body?.data) })

  const conflict = await exchange("/api/credential", "POST", {
    id: "cred_fixed",
    integrationID: "fixture-integration",
    value: { type: "key", key: "other" },
  })
  assert.equal(conflict.status, 409, `conflict: ${JSON.stringify(conflict)}`)
  records.push({ name: "credential create conflict", status: conflict.status, body: conflict.body })

  const second = await exchange("/api/credential", "POST", {
    integrationID: "fixture-integration",
    label: "Secondary",
    value: { type: "key", key: "secret-two" },
    activate: false,
  })
  assert.equal(second.status, 200, `create second: ${JSON.stringify(second)}`)
  const secondID = (second.body?.data as { id: string }).id
  records.push({ name: "credential create inactive", status: second.status, body: summarize(second.body.data) })

  const listed = (await exchange("/api/credential")).body?.data as {
    id: string
    label: string
    active: boolean
  }[]
  const activeLabels = listed.filter((e) => e.active).map((e) => e.label)
  assert.deepEqual(activeLabels, ["Primary"], `actives: ${JSON.stringify(listed)}`)
  records.push({ name: "credential list one active", status: 200, body: { count: listed.length, activeLabels } })

  const activated = await exchange(`/api/credential/${secondID}/activate`, "POST")
  assert.equal(activated.status, 204, `activate: ${JSON.stringify(activated)}`)
  records.push({ name: "credential activate", status: activated.status, body: null })

  const relabeled = await exchange(`/api/credential/${secondID}`, "PATCH", { label: "Renamed" })
  assert.equal(relabeled.status, 204, `update: ${JSON.stringify(relabeled)}`)
  records.push({ name: "credential update label", status: relabeled.status, body: null })

  const after = (await exchange("/api/credential")).body?.data as { id: string; label: string; active: boolean }[]
  assert.equal(after.find((e) => e.id === secondID)?.label, "Renamed")
  assert.deepEqual(after.filter((e) => e.active).map((e) => e.id), [secondID])
  records.push({ name: "credential list after activate", status: 200, body: { labels: after.map((e) => e.label), activeCount: after.filter((e) => e.active).length } })

  const removed = await exchange(`/api/credential/${secondID}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "credential remove", status: removed.status, body: null })

  const final = (await exchange("/api/credential")).body?.data as { id: string; label: string; active: boolean }[]
  assert.deepEqual(final.filter((e) => e.active).map((e) => e.id), ["cred_fixed"], `fallback active: ${JSON.stringify(final)}`)
  records.push({ name: "credential remove falls back", status: 200, body: { activeIDs: final.filter((e) => e.active).map((e) => e.id) } })
  return records
}

async function recordDebugGroup(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  await api("/api/session", "POST", {
    id: "ses_debug_fixture",
    title: "Debug group fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const listed = await exchange("/api/debug/location")
  assert.equal(listed.status, 200, `list: ${JSON.stringify(listed)}`)
  const locations = (listed.body?.data ?? listed.body) as { directory: string }[]
  const hasRoot = locations.some((loc) => loc.directory === root)
  records.push({ name: "debug location list", status: listed.status, body: { hasRoot, count: locations.length } })

  const evicted = await exchange(`/api/debug/location?location[directory]=${encodeURIComponent(root)}`, "DELETE")
  assert.equal(evicted.status, 204, `evict: ${JSON.stringify(evicted)}`)
  records.push({ name: "debug location evict", status: evicted.status, body: null })

  const heapDir = path.join(root, "heap-out")
  const heap = await exchange(`/api/debug/heap-dump?directory=${encodeURIComponent(heapDir)}`, "POST")
  assert.equal(heap.status, 200, `heap: ${JSON.stringify(heap)}`)
  const heapBody = (heap.body?.data ?? heap.body) as { path: string; pid: number; memory: { rss: number } }
  assert.ok(heapBody.path.startsWith(heapDir), `heap path: ${heapBody.path}`)
  assert.ok(heapBody.pid > 0 && heapBody.memory.rss > 0, `heap body: ${JSON.stringify(heapBody)}`)
  records.push({ name: "debug heap dump", status: heap.status, body: { pathInDir: heapBody.path.startsWith(heapDir), hasPid: heapBody.pid > 0, hasRss: heapBody.memory.rss > 0 } })

  const badDir = await exchange("/api/debug/heap-dump?directory=relative/path", "POST")
  assert.equal(badDir.status, 400, `bad dir: ${JSON.stringify(badDir)}`)
  records.push({ name: "debug heap dump relative dir", status: badDir.status, body: badDir.body })
  return records
}

async function recordWorktreeList(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const session = (await api("/api/session", "POST", {
    id: "ses_worktree_fixture",
    title: "Worktree list fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })) as { projectID: string }

  const listed = await exchange(`/api/worktree?projectID=${encodeURIComponent(session.projectID)}`)
  assert.equal(listed.status, 200, `list: ${JSON.stringify(listed)}`)
  const entries = (listed.body?.data ?? listed.body) as { directory: string; strategy?: string }[]
  assert.ok(Array.isArray(entries), `list shape: ${JSON.stringify(listed.body)}`)
  records.push({ name: "worktree list empty", status: listed.status, body: { count: entries.length } })

  const missingProject = await exchange(`/api/worktree?projectID=${encodeURIComponent("prj_missing_fixture")}`)
  assert.equal(missingProject.status, 404, `missing project: ${JSON.stringify(missingProject)}`)
  records.push({ name: "worktree list missing project", status: missingProject.status, body: missingProject.body })
  return records
}

async function recordMediaGet(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const authorization = `Basic ${btoa(`opencode:${password}`)}`
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_media_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Media get fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  // 1x1 transparent PNG (same fixture as --session-attach-media).
  const png = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAAEUlEQVR4nGP4z8AARwgWXg4ArpMP8aaUSCMAAAAASUVORK5CYII=",
    "base64",
  )
  const createdResp = await fetch(new URL(`/api/experimental/blob?sessionID=${id}`, origin), {
    method: "POST",
    headers: { authorization, "content-type": "image/png" },
    body: png,
  })
  const createdText = await createdResp.text()
  assert.equal(createdResp.status, 200, `create: ${createdResp.status} ${createdText}`)
  const created = JSON.parse(createdText) as { data: { id: string } }
  void created
  const hash = new Bun.CryptoHasher("sha256").update(png).digest("hex")

  fixture.release()
  await api(`/api/session/${id}/prompt`, "POST", {
    text: "Look at this image.",
    files: [{ uri: `data:image/png;base64,${png.toString("base64")}`, name: "pixel.png" }],
  })
  await api(`/api/experimental/session/${id}/wait`, "POST")

  const got = await fetch(new URL(`/api/experimental/media/${hash}`, origin), { headers: { authorization } })
  const gotText = await got.text()
  records.push({
    name: "media get referenced",
    status: got.status,
    body: got.status === 200 ? { isPng: gotText === png.toString("binary"), contentType: got.headers.get("content-type"), etag: got.headers.get("etag") } : gotText,
  })

  const unreferenced = new Bun.CryptoHasher("sha256").update("never referenced").digest("hex")
  const missing = await exchange(`/api/experimental/media/${unreferenced}`)
  assert.equal(missing.status, 404, `unreferenced: ${JSON.stringify(missing)}`)
  records.push({ name: "media get unreferenced", status: missing.status, body: missing.body })

  const invalid = await exchange(`/api/experimental/media/not-a-hash`)
  assert.ok(invalid.status >= 400, `invalid hash: ${JSON.stringify(invalid)}`)
  records.push({ name: "media get invalid hash", status: invalid.status, body: invalid.body })
  return records
}

async function recordVoiceModels(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const reply = await exchange("/api/experimental/voice/models")
  assert.equal(reply.status, 200, `models: ${JSON.stringify(reply)}`)
  const data = (reply.body?.data ?? reply.body) as {
    models: { model: string; engine: string; provider: string; transports: string[]; available: boolean }[]
    default?: string
  }
  const engines = [...new Set(data.models.map((m) => m.engine))]
  const allUnavailable = data.models.every((m) => !m.available)
  records.push({
    name: "voice models catalog",
    status: reply.status,
    body: { engines, count: data.models.length, allUnavailable, hasDefault: data.default !== undefined },
  })
  return records
}

async function recordWorktreeGroup(
  origin: string,
  root: string,
  repo: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const session = (await api("/api/session", "POST", {
    id: "ses_worktree_group",
    title: "Worktree group fixture",
    agent: "build",
    location: { directory: repo },
    model: fixture.model,
  })) as { projectID: string }
  const projectID = session.projectID
  const parent = path.join(root, "wt-parent")
  await mkdir(parent, { recursive: true })

  const created = await exchange("/api/worktree", "POST", {
    projectID,
    directory: parent,
    name: "linked-one",
  })
  assert.equal(created.status, 200, `create: ${JSON.stringify(created)}`)
  const createdBody = (created.body?.data ?? created.body) as { directory: string }
  const { existsSync } = await import("node:fs")
  assert.ok(existsSync(path.join(createdBody.directory, "tracked.txt")), `worktree content: ${createdBody.directory}`)
  records.push({ name: "worktree create", status: created.status, body: { inParent: createdBody.directory.startsWith(parent), hasTracked: existsSync(path.join(createdBody.directory, "tracked.txt")) } })

  const listedReply = await exchange(`/api/worktree?projectID=${encodeURIComponent(projectID)}`)
  assert.equal(listedReply.status, 200, `list: ${JSON.stringify(listedReply)}`)
  const listed = (listedReply.body?.data ?? listedReply.body) as { directory: string; strategy?: string }[]
  assert.ok(listed.some((e) => e.directory === createdBody.directory), `listed: ${JSON.stringify(listed)}`)
  records.push({ name: "worktree list after create", status: 200, body: { entries: listed.map((e) => ({ strategy: e.strategy ?? null, isCreated: e.directory === createdBody.directory })) } })

  const refreshed = await exchange("/api/worktree/refresh", "POST", { projectID })
  assert.equal(refreshed.status, 204, `refresh: ${JSON.stringify(refreshed)}`)
  records.push({ name: "worktree refresh", status: refreshed.status, body: null })

  const removed = await exchange("/api/worktree", "DELETE", { projectID, directory: createdBody.directory, force: false })
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "worktree remove", status: removed.status, body: { gone: !existsSync(createdBody.directory) } })

  const afterReply = await exchange(`/api/worktree?projectID=${encodeURIComponent(projectID)}`)
  const after = (afterReply.body?.data ?? afterReply.body) as { directory: string }[]
  assert.equal(after.some((e) => e.directory === createdBody.directory), false)
  records.push({ name: "worktree list after remove", status: 200, body: { count: after.length } })
  return records
}

async function recordVoiceSession(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)

  const unknown = await exchange("/api/experimental/voice/session", "POST", {
    model: "nope-model",
    transport: { type: "websocket" },
  })
  assert.equal(unknown.status, 400, `unknown: ${JSON.stringify(unknown)}`)
  const unknownBody = unknown.body as { _tag: string; message: string }
  assert.ok(unknownBody.message.startsWith("Unsupported voice model: nope-model. This server lists "), `message: ${unknownBody.message}`)
  records.push({ name: "voice session unknown model", status: unknown.status, body: { _tag: unknownBody._tag, startsWithUnsupported: true, listsNoneOrModels: unknownBody.message.includes("This server lists ") } })

  const noKey = await exchange("/api/experimental/voice/session", "POST", {
    model: "grok-voice-3.0",
    transport: { type: "websocket" },
  })
  assert.equal(noKey.status, 503, `no key: ${JSON.stringify(noKey)}`)
  records.push({ name: "voice session no credential", status: noKey.status, body: noKey.body })

  const badTransport = await exchange("/api/experimental/voice/session", "POST", {
    model: "grok-voice-3.0",
    transport: { type: "webrtc", sdp: "v=0\r\n" },
  })
  records.push({ name: "voice session bad transport", status: badTransport.status, body: badTransport.body })
  return records
}

async function recordSessionRevert(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_revert_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session revert fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  fixture.release()
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_revert_first", text: "First prompt." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const before = (await api(`/api/session/${id}/message`)) as { id: string; type: string }[]
  const firstUser = before.find((m) => m.type === "user")!.id

  const staged = await exchange(`/api/session/${id}/revert/stage`, "POST", { messageID: firstUser })
  assert.equal(staged.status, 200, `stage: ${JSON.stringify(staged)}`)
  const stagedRevert = staged.body?.data as { messageID: string; files?: unknown[] }
  assert.equal(stagedRevert.messageID, firstUser)
  records.push({ name: "revert stage", status: staged.status, body: { messageID: stagedRevert.messageID, filesCount: stagedRevert.files?.length ?? null } })

  const stagedInfo = (await api(`/api/session/${id}`)) as { revert?: { messageID: string } }
  assert.equal(stagedInfo.revert?.messageID, firstUser, `staged info: ${JSON.stringify(stagedInfo.revert)}`)
  records.push({ name: "revert staged on session", status: 200, body: { messageID: stagedInfo.revert?.messageID } })

  const cleared = await exchange(`/api/session/${id}/revert`, "DELETE")
  assert.equal(cleared.status, 204, `clear: ${JSON.stringify(cleared)}`)
  records.push({ name: "revert clear", status: cleared.status, body: null })

  const clearedInfo = (await api(`/api/session/${id}`)) as { revert?: unknown }
  assert.equal(clearedInfo.revert, undefined, `cleared info: ${JSON.stringify(clearedInfo)}`)
  records.push({ name: "revert cleared on session", status: 200, body: { hasRevert: clearedInfo.revert !== undefined } })

  const restaged = await exchange(`/api/session/${id}/revert/stage`, "POST", { messageID: firstUser })
  assert.equal(restaged.status, 200, `restage: ${JSON.stringify(restaged)}`)
  const committed = await exchange(`/api/session/${id}/revert/commit`, "POST")
  assert.equal(committed.status, 204, `commit: ${JSON.stringify(committed)}`)
  const afterCommit = (await api(`/api/session/${id}/message`)) as { id: string }[]
  assert.equal(afterCommit.some((m) => m.id === firstUser), false, "commit must delete from boundary on")
  records.push({ name: "revert commit truncates", status: committed.status, body: { remaining: afterCommit.length } })

  const missingMessage = await exchange(`/api/session/${id}/revert/stage`, "POST", { messageID: "msg_missing_fixture" })
  assert.equal(missingMessage.status, 404, `missing message: ${JSON.stringify(missingMessage)}`)
  records.push({ name: "revert stage missing message", status: missingMessage.status, body: missingMessage.body })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/revert/stage`, "POST", { messageID: firstUser })
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "revert missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordSessionForm(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_form_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Session form fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  const fields = [
    { key: "name", type: "string", title: "Name", required: true },
    { key: "agree", type: "boolean", required: true },
  ]

  const created = await exchange(`/api/session/${id}/form`, "POST", { id: "frm_fixed", title: "Survey", fields })
  assert.equal(created.status, 200, `create: ${JSON.stringify(created)}`)
  const form = created.body?.data as { id: string; title: string; fields: unknown[] }
  assert.equal(form.id, "frm_fixed")
  records.push({ name: "form create", status: created.status, body: { id: form.id, title: form.title, fields: form.fields.length } })

  const conflict = await exchange(`/api/session/${id}/form`, "POST", { id: "frm_fixed", title: "Again", fields })
  assert.equal(conflict.status, 409, `conflict: ${JSON.stringify(conflict)}`)
  records.push({ name: "form create conflict", status: conflict.status, body: conflict.body })

  const invalid = await exchange(`/api/session/${id}/form`, "POST", {
    title: "Bad",
    fields: [
      { key: "dup", type: "string" },
      { key: "dup", type: "string" },
    ],
  })
  assert.equal(invalid.status, 400, `invalid fields: ${JSON.stringify(invalid)}`)
  records.push({ name: "form invalid fields", status: invalid.status, body: invalid.body })

  const listed = (await api(`/api/session/${id}/form`)) as { id: string }[]
  assert.deepEqual(listed.map((f) => f.id), ["frm_fixed"])
  records.push({ name: "form list pending", status: 200, body: { ids: listed.map((f) => f.id) } })

  const detail = (await api(`/api/session/${id}/form/frm_fixed`)) as { id: string; state: { status: string } }
  assert.equal(detail.state.status, "pending")
  records.push({ name: "form get pending", status: 200, body: { state: detail.state.status } })

  const badAnswer = await exchange(`/api/session/${id}/form/frm_fixed/reply`, "POST", { answer: { agree: true } })
  assert.equal(badAnswer.status, 400, `bad answer: ${JSON.stringify(badAnswer)}`)
  records.push({ name: "form reply missing required", status: badAnswer.status, body: badAnswer.body })

  const replied = await exchange(`/api/session/${id}/form/frm_fixed/reply`, "POST", {
    answer: { name: "Ada", agree: true },
  })
  assert.equal(replied.status, 204, `reply: ${JSON.stringify(replied)}`)
  records.push({ name: "form reply", status: replied.status, body: null })

  const answered = (await api(`/api/session/${id}/form/frm_fixed`)) as { state: { status: string; answer?: Record<string, unknown> } }
  assert.equal(answered.state.status, "answered")
  assert.equal(answered.state.answer?.name, "Ada")
  records.push({ name: "form get answered", status: 200, body: { state: answered.state.status, name: answered.state.answer?.name } })

  const settled = await exchange(`/api/session/${id}/form/frm_fixed/reply`, "POST", { answer: { name: "Bob", agree: true } })
  assert.equal(settled.status, 409, `settled reply: ${JSON.stringify(settled)}`)
  records.push({ name: "form reply settled", status: settled.status, body: settled.body })

  const second = await exchange(`/api/session/${id}/form`, "POST", { title: "Second", fields })
  assert.equal(second.status, 200, `create second: ${JSON.stringify(second)}`)
  const secondID = (second.body?.data as { id: string }).id
  const cancelled = await exchange(`/api/session/${id}/form/${secondID}?message=user%20skipped`, "DELETE")
  assert.equal(cancelled.status, 204, `cancel: ${JSON.stringify(cancelled)}`)
  records.push({ name: "form cancel", status: cancelled.status, body: null })

  const cancelledDetail = (await api(`/api/session/${id}/form/${secondID}`)) as { state: { status: string; message?: string } }
  assert.equal(cancelledDetail.state.status, "cancelled")
  records.push({ name: "form get cancelled", status: 200, body: { state: cancelledDetail.state.status, message: cancelledDetail.state.message ?? null } })

  const missingForm = await exchange(`/api/session/${id}/form/frm_missing`)
  assert.equal(missingForm.status, 404, `missing form: ${JSON.stringify(missingForm)}`)
  records.push({ name: "form get missing", status: missingForm.status, body: missingForm.body })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/form`)
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "form missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordContextUsage(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_ctxusage_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Context usage fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const emptyUsage = await exchange(`/api/experimental/session/${id}/context/usage`)
  assert.equal(emptyUsage.status, 200, `usage empty: ${JSON.stringify(emptyUsage)}`)
  const emptyBody = emptyUsage.body?.data as {
    sessionID: string
    throughSeq: number
    compacted: boolean
    compactionCount: number
    window: { limit: number; measured: number }
    buckets: unknown[]
    steps: unknown[]
    prompt: { source: string }
  }
  assert.equal(emptyBody.sessionID, id)
  records.push({
    name: "context usage empty session",
    status: emptyUsage.status,
    body: { throughSeq: emptyBody.throughSeq, compacted: emptyBody.compacted, limit: emptyBody.window.limit, buckets: emptyBody.buckets.length, steps: emptyBody.steps.length, source: emptyBody.prompt.source },
  })

  fixture.release()
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_ctx_first", text: "First prompt." })
  await api(`/api/experimental/session/${id}/wait`, "POST")

  const usage = await exchange(`/api/experimental/session/${id}/context/usage`)
  assert.equal(usage.status, 200, `usage: ${JSON.stringify(usage)}`)
  const usageBody = usage.body?.data as {
    throughSeq: number
    window: { limit: number; measured: number; lastOutput: number }
    prompt: { source: string }
  }
  assert.ok(usageBody.throughSeq > 0, `throughSeq: ${usageBody.throughSeq}`)
  // TS attributes the live prompt (source "live", measured > 0) after a turn;
  // the preview reports its estimated scaffold (measured = last step input).
  records.push({
    name: "context usage after turn",
    status: usage.status,
    body: { throughSeqPositive: usageBody.throughSeq > 0, limit: usageBody.window.limit, measured: usageBody.window.measured, source: usageBody.prompt.source },
  })

  const raw = await exchange(`/api/experimental/session/${id}/context/raw`)
  assert.equal(raw.status, 200, `raw: ${JSON.stringify(raw)}`)
  const rawBody = raw.body?.data as { throughSeq: number; measuredPrompt: number; parts: unknown[]; source: string }
  records.push({
    name: "context raw after turn",
    status: raw.status,
    body: { throughSeqPositive: rawBody.throughSeq > 0, measuredPrompt: rawBody.measuredPrompt, parts: rawBody.parts.length, source: rawBody.source },
  })

  const missing = await exchange(`/api/experimental/session/ses_missing_fixture/context/usage`)
  assert.equal(missing.status, 404, `missing: ${JSON.stringify(missing)}`)
  records.push({ name: "context usage missing session", status: missing.status, body: missing.body })
  return records
}

async function recordPermissionFlagUsage(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_permission_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Permission fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
    permissions: [{ action: "dangerous_action", resource: "*", effect: "ask" }],
  })

  const flags = (await api("/api/experimental/flag")) as Record<string, boolean>
  records.push({ name: "flag get", status: 200, body: flags })

  const limits = (await api("/api/experimental/usage/limits")) as unknown
  records.push({ name: "usage limits", status: 200, body: limits })

  const allowed = await exchange(`/api/session/${id}/permission`, "POST", {
    id: "per_allow_fixed",
    action: "read",
    resources: ["fixture.txt"],
  })
  assert.equal(allowed.status, 200, `allowed: ${JSON.stringify(allowed)}`)
  records.push({ name: "permission create allowed", status: allowed.status, body: allowed.body })

  const denied = await exchange(`/api/session/${id}/permission`, "POST", {
    id: "per_deny_fixed",
    action: "dangerous_action",
    resources: ["target"],
    save: ["target"],
  })
  assert.equal(denied.status, 200, `denied-check: ${JSON.stringify(denied)}`)
  records.push({ name: "permission create ask", status: denied.status, body: denied.body })

  const saved0 = (await api("/api/permission/saved")) as { id: string }[]
  records.push({ name: "permission saved list empty", status: 200, body: { count: saved0.length } })

  const pending = (await api(`/api/session/${id}/permission`)) as { id: string; action: string }[]
  records.push({ name: "permission session list", status: 200, body: pending.map((r) => ({ id: r.id, action: r.action })) })

  const allPending = (await api("/api/permission/request")) as { id: string }[]
  records.push({ name: "permission request list", status: 200, body: { count: allPending.length } })

  const got = (await api(`/api/session/${id}/permission/per_deny_fixed`)) as { id: string; action: string }
  records.push({ name: "permission get", status: 200, body: { id: got.id, action: got.action } })

  const conflict = await exchange(`/api/session/${id}/permission`, "POST", {
    id: "per_deny_fixed",
    action: "dangerous_action",
    resources: ["target"],
  })
  assert.equal(conflict.status, 409, `conflict: ${JSON.stringify(conflict)}`)
  records.push({ name: "permission create conflict", status: conflict.status, body: conflict.body })

  const replied = await exchange(`/api/session/${id}/permission/per_deny_fixed/reply`, "POST", {
    decision: "always",
  })
  records.push({ name: "permission reply always", status: replied.status, body: replied.body })

  const afterReply = (await api(`/api/session/${id}/permission`)) as { id: string }[]
  records.push({ name: "permission session list after reply", status: 200, body: { count: afterReply.length } })

  const saved1 = (await api("/api/permission/saved")) as { id: string; action: string; resource: string }[]
  records.push({ name: "permission saved list after always", status: 200, body: saved1.map((s) => ({ action: s.action, resource: s.resource })) })

  const savedID = saved1[0]?.id
  if (savedID) {
    const updated = await exchange(`/api/permission/saved/${savedID}`, "PATCH", { resource: "other-target" })
    assert.equal(updated.status, 200, `saved update: ${JSON.stringify(updated)}`)
    const updatedBody = updated.body?.data as { resource: string }
    records.push({ name: "permission saved update", status: updated.status, body: { resource: updatedBody.resource } })

    const removed = await exchange(`/api/permission/saved/${savedID}`, "DELETE")
    assert.equal(removed.status, 204, `saved remove: ${JSON.stringify(removed)}`)
    records.push({ name: "permission saved remove", status: removed.status, body: null })

    const saved2 = (await api("/api/permission/saved")) as unknown[]
    records.push({ name: "permission saved list after remove", status: 200, body: { count: saved2.length } })
  }

  const missingSaved = await exchange(`/api/permission/saved/psv_missing`, "PATCH", { resource: "x" })
  assert.equal(missingSaved.status, 404, `missing saved update: ${JSON.stringify(missingSaved)}`)
  records.push({ name: "permission saved update missing", status: missingSaved.status, body: missingSaved.body })

  const missingRequest = await exchange(`/api/session/${id}/permission/per_missing`)
  assert.equal(missingRequest.status, 404, `missing request: ${JSON.stringify(missingRequest)}`)
  records.push({ name: "permission get missing", status: missingRequest.status, body: missingRequest.body })

  const missingSession = await exchange(`/api/session/ses_missing_fixture/permission`)
  assert.equal(missingSession.status, 404, `missing session: ${JSON.stringify(missingSession)}`)
  records.push({ name: "permission missing session", status: missingSession.status, body: missingSession.body })
  return records
}

async function recordSessionStats(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_stats_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Stats fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  fixture.release()
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_stats_first", text: "First prompt." })
  await api(`/api/experimental/session/${id}/wait`, "POST")

  const summarize = (info: {
    sessions: number
    subagents: number
    prompts: number
    steps: number
    tokens: { input: number; output: number; reasoning: number; cache: { read: number; write: number } }
    tools: { mode: string; totals?: { calls: number; succeeded: number; failed: number; unfinished: number } }
    activeDays: number
    streak: number
    activity: { date: string; steps: number }[]
    models: { model: { providerID: string; id: string }; steps: number }[]
    range: { from: number; to: number }
  }) => ({
    sessions: info.sessions,
    subagents: info.subagents,
    prompts: info.prompts,
    steps: info.steps,
    input: info.tokens.input,
    toolMode: info.tools.mode,
    toolCalls: info.tools.totals?.calls ?? null,
    activeDays: info.activeDays,
    streak: info.streak,
    activitySteps: info.activity.map((a) => a.steps),
    modelSteps: info.models.map((m) => m.steps),
    rangePositive: info.range.to >= info.range.from,
  })

  const stats = (await api("/api/experimental/session/stats")) as never
  records.push({ name: "session stats default", status: 200, body: summarize(stats) })

  const detail = (await api("/api/experimental/session/stats?tools=detail")) as never
  records.push({ name: "session stats detail", status: 200, body: summarize(detail) })

  const none = (await api("/api/experimental/session/stats?tools=none&from=0&to=1")) as never
  records.push({ name: "session stats empty range", status: 200, body: summarize(none) })

  const badRange = await exchange("/api/experimental/session/stats?from=10&to=10")
  assert.equal(badRange.status, 400, `bad range: ${JSON.stringify(badRange)}`)
  records.push({ name: "session stats bad range", status: badRange.status, body: badRange.body })

  const badZone = await exchange("/api/experimental/session/stats?timezone=Not/AZone")
  assert.equal(badZone.status, 400, `bad zone: ${JSON.stringify(badZone)}`)
  records.push({ name: "session stats bad timezone", status: badZone.status, body: badZone.body })
  return records
}

async function recordGenerateMedia(
  origin: string,
  _root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const shape = (reply: { status: number; body: { _tag?: string; data?: unknown } | null }) =>
    reply.body && "_tag" in reply.body ? reply.body : { data: reply.body?.data ?? null }
  // TS resolves media models against its full catalog (the fixture provider
  // exists only in this preview's inline config), so TS answers 404 while the
  // preview answers 422 UnsupportedModel. Record tags for the fixture rows.
  const tagShape = (reply: { status: number; body: { _tag?: string } | null }) => ({ tag: reply.body?._tag ?? null })
  const image = await exchange("/api/experimental/generate/image", "POST", {
    model: fixture.model,
    prompt: "Draw a cat.",
  })
  records.push({ name: "generate image fixture model", status: image.status, body: tagShape(image) })

  const transcript = await exchange("/api/experimental/generate/transcription", "POST", {
    model: fixture.model,
    audio: { data: "UklGRg==", mime: "audio/wav" },
  })
  records.push({ name: "generate transcription fixture model", status: transcript.status, body: tagShape(transcript) })

  const decisions = await exchange("/api/experimental/generate/decisions", "POST", {
    model: fixture.model,
    input: [{ type: "text", text: "Evidence." }],
    questions: [{ type: "predicate", name: "q1", instructions: "Is it true?" }],
  })
  records.push({ name: "generate decisions fixture model", status: decisions.status, body: tagShape(decisions) })

  const dupes = await exchange("/api/experimental/generate/decisions", "POST", {
    model: fixture.model,
    input: [{ type: "text", text: "Evidence." }],
    questions: [
      { type: "predicate", name: "q1", instructions: "A?" },
      { type: "predicate", name: "q1", instructions: "B?" },
    ],
  })
  records.push({ name: "generate decisions duplicate names", status: dupes.status, body: shape(dupes) })

  const video = await exchange("/api/experimental/generate/video", "POST", {
    model: fixture.model,
    prompt: "Animate a cat.",
  })
  records.push({ name: "generate video fixture model", status: video.status, body: tagShape(video) })

  const missing = await exchange("/api/experimental/generate/image", "POST", {
    model: { providerID: "nope-provider", id: "nope-model" },
    prompt: "Draw.",
  })
  records.push({ name: "generate image missing model", status: missing.status, body: shape(missing) })

  const videoMissing = await exchange("/api/experimental/generate/video/video_abcdef012345abcdefghijklmn")
  records.push({ name: "generate video get missing", status: videoMissing.status, body: shape(videoMissing) })
  return records
}

async function recordIntegrationGroup(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  // Plugin fixture must exist before the first location read so activation
  // (which happens at location boot) captures its integration methods.
  {
    const pluginDir = path.join(root, ".opencode", "plugin", "command-plugin")
    await mkdir(pluginDir, { recursive: true })
    const authScript = path.join(root, "auth.sh")
    const slowScript = path.join(root, "slow.sh")
    const slowMarker = path.join(root, "slow-marker.txt")
    await writeFile(authScript, "#!/bin/sh\nprintf 'cmd-fixture-credential'\n", { mode: 0o755 })
    await writeFile(
      slowScript,
      `#!/bin/sh\nprintf 'started\\n' > '${slowMarker}'\nsleep 30\nprintf 'finished\\n' >> '${slowMarker}'\nprintf 'slow-credential'\n`,
      { mode: 0o755 },
    )
    await writeFile(
      path.join(pluginDir, "server.js"),
      [
        "export default {",
        "  id: \"fixture.command-integration\",",
        "  async setup(ctx) {",
        "    await ctx.integration.transform((editor) => {",
        "      editor.update(\"fixture-cmd\", (integration) => { integration.name = \"Fixture CMD\" })",
        "      editor.method.update({ integrationID: \"fixture-cmd\", method: { id: \"auth\", type: \"command\", label: \"Fixture auth\", command: [" + JSON.stringify(authScript) + "] } })",
        "      editor.method.update({ integrationID: \"fixture-cmd\", method: { id: \"slow\", type: \"command\", label: \"Fixture slow\", command: [" + JSON.stringify(slowScript) + "] } })",
        "      editor.method.update({",
        "        integrationID: \"fixture-oauth\",",
        "        method: { id: \"codeflow\", type: \"oauth\", label: \"Fixture code\" },",
        "        authorize: async (answer) => ({",
        "          mode: \"code\",",
        "          url: \"https://example.invalid/oauth?state=fixture\",",
        "          instructions: \"Paste the code\",",
        "          callback: async (code) => ({ type: \"oauth\", methodID: \"codeflow\", access: \"access-\" + code, refresh: \"refresh-\" + code, expires: 1893456000000, metadata: { server: \"https://example.invalid\" } }),",
        "        }),",
        "        label: (credential) => \"derived:\" + credential.access,",
        "      })",
        "      editor.method.update({",
        "        integrationID: \"fixture-oauth\",",
        "        method: { id: \"autoflow\", type: \"oauth\", label: \"Fixture auto\" },",
        "        authorize: async (answer) => ({",
        "          mode: \"auto\",",
        "          url: \"https://example.invalid/device\",",
        "          instructions: \"Approve on your device\",",
        "          callback: Promise.resolve({ type: \"oauth\", methodID: \"autoflow\", access: \"auto-access\", refresh: \"auto-refresh\", expires: 1893456000000 }),",
        "        }),",
        "      })",
        "      editor.method.update({",
        "        integrationID: \"fixture-oauth\",",
        "        method: { id: \"pasteflow\", type: \"oauth\", label: \"Fixture paste\" },",
        "        authorize: async (answer) => {",
        "          let release",
        "          const gate = new Promise((resolve) => { release = resolve })",
        "          const doSubmit = async (code) => { await ctx.storage.set(\"paste-code\", code); release(code) }",
        "          return {",
        "            mode: \"auto\",",
        "            url: \"https://example.invalid/paste\",",
        "            instructions: \"Paste the redirect code\",",
        "            callback: gate.then((code) => ({ type: \"oauth\", methodID: \"pasteflow\", access: \"paste-\" + code, refresh: \"paste-refresh\", expires: 1893456000000 })),",
        "            submit: async (code) => { await doSubmit(code) },",
        "          }",
        "        },",
        "        refresh: async (credential) => { await ctx.storage.set(\"refreshed-from\", credential.access); return { ...credential, access: \"refreshed-access\", refresh: \"refreshed-refresh\", expires: Date.now() + 3600000 } },",
        "        revoke: async (credential) => { await ctx.storage.set(\"revoked-access\", credential.access) },",
        "      })",
        "      editor.method.update({",
        "        integrationID: \"fixture-oauth\",",
        "        method: { id: \"expiring\", type: \"oauth\", label: \"Fixture expiring\" },",
        "        authorize: async (answer) => ({",
        "          mode: \"code\",",
        "          url: \"https://example.invalid/expiring\",",
        "          instructions: \"Paste the expiring code\",",
        "          callback: async (code) => ({ type: \"oauth\", methodID: \"expiring\", access: \"stale-access\", refresh: \"stale-refresh\", expires: 1000 }),",
        "        }),",
        "        refresh: async (credential) => { await ctx.storage.set(\"refreshed-from\", credential.access); return { ...credential, access: \"refreshed-access\", refresh: \"refreshed-refresh\", expires: Date.now() + 3600000 } },",
        "        revoke: async (credential) => { await ctx.storage.set(\"revoked-access\", credential.access) },",
        "      })",
        "    })",
        "    await ctx.command.transform((editor) => {",
        "      editor.add({",
        "        name: \"oauth-marks-run\",",
        "        description: \"Report plugin oauth side-effect marks\",",
        "        execute: async (input) => {",
        "          const marks = []",
        "          for (const key of [\"paste-code\", \"refreshed-from\", \"revoked-access\"]) marks.push(key + \"=\" + String(await ctx.storage.get(key)))",
        "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"oauth-marks:\" + marks.join(\";\"), delivery: \"steer\" })",
        "        },",
        "      })",
        "      editor.add({",
        "        name: \"oauth-resolve-run\",",
        "        description: \"Resolve the active fixture-oauth connection\",",
        "        execute: async (input) => {",
        "          const active = await ctx.integration.connection.active(\"fixture-oauth\")",
        "          const resolved = active ? await ctx.integration.connection.resolve(active) : undefined",
        "          const listed = await ctx.integration.list()",
        "          const listHas = (listed.data ?? []).some((i) => i.id === \"fixture-oauth\")",
        "          const got = await ctx.integration.get({ integrationID: \"fixture-oauth\" }).then((v) => v, () => null)",
        "          const connCount = got ? ((got.data ?? got).connections ?? []).length : -1",
        "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"oauth-resolved:\" + String(resolved && resolved.access) + \":active=\" + String(active && active.id) + \":listHas=\" + String(listHas) + \":conn=\" + String(connCount), delivery: \"steer\" })",
        "        },",
        "      })",
        "    })",
        "  },",
        "}",
        "",
      ].join("\n"),
    )
  }
  const summarize = (list: { id: string; name: string; methods: { type: string }[]; connections: unknown[] }[]) =>
    list.map((item) => ({ id: item.id, name: item.name, methods: item.methods.map((m) => m.type), connections: item.connections.length }))

  // TS registers the builtin catalog async at location boot; settle like the
  // catalog probes (poll rows rename to the settled name). The summary sorts
  // by id: TS orders by `localeCompare` name (ICU), which Rust approximates.
  // Settlement waits for the config-layer entry too: TS applies the config
  // provider plugin after the models.dev base lands.
  let listed = await exchange("/api/integration")
  assert.equal(listed.status, 200, `list: ${JSON.stringify(listed)}`)
  let integrations = listed.body?.data as { id: string; name: string; methods: { type: string }[]; connections: unknown[] }[]
  for (let attempt = 0; attempt < 60 && !integrations.some((item) => item.id === "session-fixture"); attempt++) {
    await Bun.sleep(500)
    listed = await exchange("/api/integration")
    integrations = listed.body?.data as typeof integrations
  }
  records.push({ name: "integration list", status: listed.status, body: summarize(integrations).toSorted((a, b) => a.id.localeCompare(b.id)) })

  const first = integrations[0]
  if (first) {
    const got = await exchange(`/api/integration/${first.id}`)
    assert.equal(got.status, 200, `get: ${JSON.stringify(got)}`)
    const one = got.body?.data as { id: string; name: string; methods: { type: string }[]; connections: unknown[] }
    records.push({ name: "integration get first", status: got.status, body: summarize([one])[0] })
  }

  const opencode = await exchange("/api/integration/opencode")
  records.push({ name: "integration get opencode", status: opencode.status, body: opencode.body })


  const missing = await exchange("/api/integration/nope-integration")
  records.push({ name: "integration get missing", status: missing.status, body: missing.body })

  const keyMissing = await exchange("/api/integration/nope-integration/connect/key", "POST", { key: "fixture-key" })
  records.push({ name: "integration connect key missing", status: keyMissing.status, body: keyMissing.body })

  const oauthMissing = await exchange("/api/integration/nope-integration/connect/oauth", "POST", { methodID: "device" })
  records.push({
    name: "integration oauth connect missing",
    status: oauthMissing.status,
    body: { _tag: (oauthMissing.body as { _tag?: string })?._tag ?? null, message: (oauthMissing.body as { message?: string })?.message ?? null, hasRef: typeof (oauthMissing.body as { ref?: unknown })?.ref === "string" },
  })

  const commandMissing = await exchange("/api/integration/nope-integration/connect/command", "POST", { methodID: "device" })
  records.push({ name: "integration command connect missing", status: commandMissing.status, body: commandMissing.body })

  const oauthStatusMissing = await exchange("/api/integration/nope-integration/connect/oauth/con_missing")
  records.push({ name: "integration oauth status missing", status: oauthStatusMissing.status, body: oauthStatusMissing.body })

  // connect/key: create, project as connection, default labels, form errors.
  const summarizeOne = (body: { data?: { connections?: { type: string; label?: string; method?: string }[] } }) =>
    (body.data?.connections ?? []).map((c) => ({ type: c.type, label: c.label ?? null, method: c.method ?? null }))
  const created = await exchange("/api/integration/anthropic/connect/key", "POST", { key: "fixture-anthropic-key-1" })
  records.push({ name: "integration connect key anthropic", status: created.status, body: created.body })
  const afterCreate = await exchange("/api/integration/anthropic")
  records.push({ name: "integration anthropic after connect", status: afterCreate.status, body: summarizeOne(afterCreate.body) })
  const created2 = await exchange("/api/integration/anthropic/connect/key", "POST", { key: "fixture-anthropic-key-2" })
  records.push({ name: "integration connect key anthropic second", status: created2.status, body: created2.body })
  const afterSecond = await exchange("/api/integration/anthropic")
  records.push({ name: "integration anthropic after second connect", status: afterSecond.status, body: summarizeOne(afterSecond.body) })
  const badAnswer = await exchange("/api/integration/snowflake-cortex/connect/key", "POST", {
    key: "fixture-token",
    answer: { bogus: "x" },
  })
  records.push({ name: "integration connect key unknown field", status: badAnswer.status, body: badAnswer.body })
  const missingRequired = await exchange("/api/integration/snowflake-cortex/connect/key", "POST", {
    key: "fixture-token",
    answer: {},
  })
  records.push({ name: "integration connect key missing required", status: missingRequired.status, body: missingRequired.body })
  const noKeyMethod = await exchange("/api/integration/claude-agent/connect/key", "POST", { key: "fixture-key" })
  records.push({
    name: "integration connect key no method",
    status: noKeyMethod.status,
    body: { _tag: (noKeyMethod.body as { _tag?: string })?._tag ?? null, message: (noKeyMethod.body as { message?: string })?._tag ?? (noKeyMethod.body as { message?: string })?.message ?? null },
  })
  // OAuth/command attempt lifecycle. The device grant carries a random
  // user_code, so only its stable shape is compared.
  const oc = await exchange("/api/integration/opencode/connect/oauth", "POST", { methodID: "device" })
  const ocData = oc.body?.data as { attemptID?: string; url?: string; instructions?: string; mode?: string; time?: { created?: number; expires?: number } } | undefined
  records.push({
    name: "integration oauth connect opencode device",
    status: oc.status,
    body: {
      hasAttempt: typeof ocData?.attemptID === "string" && ocData.attemptID.startsWith("con_"),
      urlPrefix: typeof ocData?.url === "string" && ocData.url.startsWith("https://opencode.ai/console/device?user_code="),
      instructionsPrefix: typeof ocData?.instructions === "string" && ocData.instructions.startsWith("Enter code: "),
      mode: ocData?.mode ?? null,
      lifetimeMs: ocData?.time ? (ocData.time.expires ?? 0) - (ocData.time.created ?? 0) : null,
    },
  })
  const ocAttempt = ocData?.attemptID
  if (ocAttempt) {
    const st = await exchange(`/api/integration/opencode/connect/oauth/${ocAttempt}`)
    records.push({ name: "integration oauth status pending", status: st.status, body: { shape: st.body?.data?.status ?? null, message: st.body?.data?.message ?? null } })
    const done = await exchange(`/api/integration/opencode/connect/oauth/${ocAttempt}/complete`, "POST", {})
    records.push({ name: "integration oauth complete auto completing", status: done.status, body: { _tag: (done.body as { _tag?: string })?._tag ?? null } })
    const cancelled = await exchange(`/api/integration/opencode/connect/oauth/${ocAttempt}`, "DELETE")
    records.push({ name: "integration oauth cancel pending", status: cancelled.status, body: cancelled.body })
    const afterCancel = await exchange(`/api/integration/opencode/connect/oauth/${ocAttempt}`)
    records.push({ name: "integration oauth status after cancel", status: afterCancel.status, body: { _tag: (afterCancel.body as { _tag?: string })?._tag ?? null } })
  }
  const badMethod = await exchange("/api/integration/anthropic/connect/oauth", "POST", { methodID: "device" })
  records.push({ name: "integration oauth connect no method", status: badMethod.status, body: { _tag: (badMethod.body as { _tag?: string })?._tag ?? null } })
  const cmdMissing = await exchange("/api/integration/anthropic/connect/command", "POST", { methodID: "nope" })
  records.push({ name: "integration command connect no method", status: cmdMissing.status, body: cmdMissing.body })
  const ocStatus = await exchange("/api/integration/opencode/connect/oauth/con_missing")
  records.push({ name: "integration oauth status missing", status: ocStatus.status, body: ocStatus.body })
  const ocComplete = await exchange("/api/integration/opencode/connect/oauth/con_missing/complete", "POST", {})
  records.push({ name: "integration oauth complete missing", status: ocComplete.status, body: ocComplete.body })
  const ocCancel = await exchange("/api/integration/opencode/connect/oauth/con_missing", "DELETE")
  records.push({ name: "integration oauth cancel missing", status: ocCancel.status, body: ocCancel.body })
  const cmdStatus = await exchange("/api/integration/anthropic/connect/command/con_missing")
  records.push({ name: "integration command status missing", status: cmdStatus.status, body: cmdStatus.body })
  const cmdCancel = await exchange("/api/integration/anthropic/connect/command/con_missing", "DELETE")
  records.push({ name: "integration command cancel missing", status: cmdCancel.status, body: cmdCancel.body })
  const snowflakeOk = await exchange("/api/integration/snowflake-cortex/connect/key", "POST", {
    key: "fixture-token",
    label: "Snowflake main",
    answer: { account: "myorg-myaccount" },
  })
  records.push({ name: "integration connect key snowflake ok", status: snowflakeOk.status, body: snowflakeOk.body })
  const afterSnowflake = await exchange("/api/integration/snowflake-cortex")
  records.push({ name: "integration snowflake after connect", status: afterSnowflake.status, body: summarizeOne(afterSnowflake.body) })

  // Plugin-registered command methods were written before the first read
  // (below in the recorder preamble); here they are exercised end-to-end.
  {
    const slowMarker = path.join(root, "slow-marker.txt")
    const listedWithPlugin = await exchange("/api/integration")
    const mine = ((listedWithPlugin.body?.data ?? []) as { id: string }[]).filter((i) => i.id === "fixture-cmd")
    records.push({ name: "integration plugin command listed", status: listedWithPlugin.status, body: mine })
    const cmd = await exchange("/api/integration/fixture-cmd/connect/command", "POST", { methodID: "auth" })
    const cmdAttempt = (cmd.body?.data as { attemptID?: string })?.attemptID
    records.push({ name: "integration plugin command connect", status: cmd.status, body: { hasAttempt: typeof cmdAttempt === "string" } })
    if (cmdAttempt) {
      let cmdStatus: { status?: number; body?: { data?: { status?: string } } } | undefined
      for (let attempt = 0; attempt < 40; attempt++) {
        cmdStatus = await exchange(`/api/integration/fixture-cmd/connect/command/${cmdAttempt}`)
        if (cmdStatus.body?.data?.status !== "pending") break
        await Bun.sleep(250)
      }
      records.push({ name: "integration plugin command settled", status: cmdStatus?.status ?? 0, body: { shape: cmdStatus?.body?.data?.status ?? null } })
      const got = await exchange("/api/integration/fixture-cmd")
      records.push({ name: "integration plugin command connection", status: got.status, body: summarizeOne(got.body) })
    }
    const slow = await exchange("/api/integration/fixture-cmd/connect/command", "POST", { methodID: "slow" })
    const slowAttempt = (slow.body?.data as { attemptID?: string })?.attemptID
    records.push({ name: "integration plugin command slow connect", status: slow.status, body: { hasAttempt: typeof slowAttempt === "string" } })
    if (slowAttempt) {
      for (let attempt = 0; attempt < 40; attempt++) {
        try {
          if ((await Bun.file(slowMarker).text()).includes("started")) break
        } catch {}
        await Bun.sleep(250)
      }
      const cancelledSlow = await exchange(`/api/integration/fixture-cmd/connect/command/${slowAttempt}`, "DELETE")
      records.push({ name: "integration plugin command slow cancel", status: cancelledSlow.status, body: cancelledSlow.body })
      await Bun.sleep(1500)
      let marker = ""
      try {
        marker = await Bun.file(slowMarker).text()
      } catch {}
      records.push({
        name: "integration plugin command slow killed",
        status: 200,
        body: { started: marker.includes("started"), finished: marker.includes("finished") },
      })
      const slowStatus = await exchange(`/api/integration/fixture-cmd/connect/command/${slowAttempt}`)
      records.push({ name: "integration plugin command slow status after cancel", status: slowStatus.status, body: { _tag: (slowStatus.body as { _tag?: string })?._tag ?? null } })
    }

    // Plugin oauth authorize (code mode): connect -> complete(code) -> credential.
    const codeConnect = await exchange("/api/integration/fixture-oauth/connect/oauth", "POST", { methodID: "codeflow" })
    const codeData = codeConnect.body?.data as { attemptID?: string; mode?: string; url?: string } | undefined
    records.push({
      name: "integration plugin oauth code connect",
      status: codeConnect.status,
      body: { hasAttempt: typeof codeData?.attemptID === "string", mode: codeData?.mode ?? null, url: codeData?.url ?? null },
    })
    if (codeData?.attemptID) {
      const noCode = await exchange(`/api/integration/fixture-oauth/connect/oauth/${codeData.attemptID}/complete`, "POST", {})
      records.push({ name: "integration plugin oauth code required", status: noCode.status, body: noCode.body })
      const done = await exchange(`/api/integration/fixture-oauth/connect/oauth/${codeData.attemptID}/complete`, "POST", { code: "abc123" })
      records.push({ name: "integration plugin oauth code complete", status: done.status, body: done.body })
      const st = await exchange(`/api/integration/fixture-oauth/connect/oauth/${codeData.attemptID}`)
      records.push({ name: "integration plugin oauth code status", status: st.status, body: { shape: st.body?.data?.status ?? null } })
      const gotCode = await exchange("/api/integration/fixture-oauth")
      records.push({ name: "integration plugin oauth code connection", status: gotCode.status, body: summarizeOne(gotCode.body) })
    }

    // Plugin oauth authorize (auto mode): callback settles in background.
    const autoConnect = await exchange("/api/integration/fixture-oauth/connect/oauth", "POST", { methodID: "autoflow" })
    const autoData = autoConnect.body?.data as { attemptID?: string; mode?: string } | undefined
    records.push({
      name: "integration plugin oauth auto connect",
      status: autoConnect.status,
      body: { hasAttempt: typeof autoData?.attemptID === "string", mode: autoData?.mode ?? null },
    })
    if (autoData?.attemptID) {
      let autoStatus: { status?: number; body?: { data?: { status?: string } } } | undefined
      for (let attempt = 0; attempt < 40; attempt++) {
        autoStatus = await exchange(`/api/integration/fixture-oauth/connect/oauth/${autoData.attemptID}`)
        if (autoStatus.body?.data?.status !== "pending") break
        await Bun.sleep(250)
      }
      records.push({ name: "integration plugin oauth auto settled", status: autoStatus?.status ?? 0, body: { shape: autoStatus?.body?.data?.status ?? null } })
      const gotAuto = await exchange("/api/integration/fixture-oauth")
      records.push({ name: "integration plugin oauth auto connection", status: gotAuto.status, body: summarizeOne(gotAuto.body) })
    }

    // Plugin oauth auto with submit (paste): complete forwards the code to
    // submit; the callback then settles in the background.
    const pasteConnect = await exchange("/api/integration/fixture-oauth/connect/oauth", "POST", { methodID: "pasteflow" })
    const pasteData = pasteConnect.body?.data as { attemptID?: string; mode?: string; paste?: boolean } | undefined
    records.push({
      name: "integration plugin oauth paste connect",
      status: pasteConnect.status,
      body: { hasAttempt: typeof pasteData?.attemptID === "string", mode: pasteData?.mode ?? null, paste: pasteData?.paste ?? null },
    })
    if (pasteData?.attemptID) {
      const pasted = await exchange(`/api/integration/fixture-oauth/connect/oauth/${pasteData.attemptID}/complete`, "POST", { code: "pastecode1" })
      records.push({ name: "integration plugin oauth paste complete", status: pasted.status, body: pasted.body })
      let pasteStatus: { status?: number; body?: { data?: { status?: string } } } | undefined
      for (let attempt = 0; attempt < 40; attempt++) {
        pasteStatus = await exchange(`/api/integration/fixture-oauth/connect/oauth/${pasteData.attemptID}`)
        if (pasteStatus.body?.data?.status !== "pending") break
        await Bun.sleep(250)
      }
      records.push({ name: "integration plugin oauth paste settled", status: pasteStatus?.status ?? 0, body: { shape: pasteStatus?.body?.data?.status ?? null, message: (pasteStatus?.body?.data as { message?: string })?.message ?? null } })
    }

    // Expiring credential: code connect creates an already-stale oauth
    // credential; resolve (via plugin command) refreshes it; deleting it
    // revokes through the implementation.
    const expConnect = await exchange("/api/integration/fixture-oauth/connect/oauth", "POST", { methodID: "expiring" })
    const expData = expConnect.body?.data as { attemptID?: string; mode?: string } | undefined
    records.push({
      name: "integration plugin oauth expiring connect",
      status: expConnect.status,
      body: { hasAttempt: typeof expData?.attemptID === "string", mode: expData?.mode ?? null },
    })
    if (expData?.attemptID) {
      const expDone = await exchange(`/api/integration/fixture-oauth/connect/oauth/${expData.attemptID}/complete`, "POST", { code: "whatever" })
      records.push({ name: "integration plugin oauth expiring complete", status: expDone.status, body: expDone.body })
    }

    // Run plugin commands in a session to exercise connection.resolve and
    // read the oauth side-effect marks from storage.
    const api = async (route: string, method = "GET", body?: unknown) => {
      const reply = await exchange(route, method, body)
      assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
      return reply.body?.data
    }
    const marksId = "ses_plugin_oauth_marks"
    await api("/api/session", "POST", { id: marksId, agent: "build", location: { directory: root }, model: fixture.model })
    await api(`/api/session/${marksId}/prompt`, "POST", { id: "msg_oauth_marks_warm", text: "Warm the model." })
    fixture.release()
    await api(`/api/experimental/session/${marksId}/wait`, "POST")
    const runMarks = async (name: string) => {
      await exchange(`/api/session/${marksId}/command`, "POST", { name, text: "go" })
      await api(`/api/experimental/session/${marksId}/wait`, "POST")
      const messages = (await api(`/api/session/${marksId}/message`)) as unknown[]
      return JSON.stringify(messages)
    }
    const resolvedFlat = await runMarks("oauth-resolve-run")
    records.push({
      name: "integration plugin oauth resolve refreshed",
      status: 200,
      body: { sawRefreshed: resolvedFlat.includes("oauth-resolved:refreshed-access"), activeId: resolvedFlat.includes(':active=cred_'), listHas: resolvedFlat.match(/listHas=([^"]*)/)?.[1] ?? null },
    })

    // Delete the refreshed expiring credential: revoke fires in-session.
    const creds = (await exchange("/api/credential")) as { body?: { data?: { id: string; integrationID: string; value?: { access?: string } }[] } }
    const stale = (creds.body?.data ?? []).find((c) => c.integrationID === "fixture-oauth" && c.value?.access === "refreshed-access")
    records.push({
      name: "integration plugin oauth revoke target",
      status: 200,
      body: { found: typeof stale?.id === "string" },
    })
    if (stale?.id) {
      const removed = await exchange(`/api/credential/${stale.id}`, "DELETE")
      records.push({ name: "integration plugin oauth revoke delete", status: removed.status, body: removed.body })
    }
    const marksFlat = await runMarks("oauth-marks-run")
    const marksMatch = marksFlat.match(/oauth-marks:([^"]*)/)
    records.push({ name: "integration plugin oauth marks", status: 200, body: { marks: marksMatch?.[1] ?? null } })
  }

  const wellknown = await exchange("/api/experimental/integration/wellknown", "POST", { url: "https://example.invalid/.well-known/opencode" })
  records.push({
    name: "integration wellknown add invalid",
    status: wellknown.status,
    body: wellknown.body && typeof wellknown.body === "object" && "_tag" in wellknown.body ? wellknown.body : { data: wellknown.body?.data ?? null },
  })
  return records
}

async function recordMcpGroup(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_mcp_fixture"
  await api("/api/session", "POST", {
    id,
    title: "MCP fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const listed = (await api("/api/mcp")) as { name: string; status: { status: string } }[]
  records.push({ name: "mcp list", status: 200, body: listed.map((s) => ({ name: s.name, status: s.status.status })) })

  const catalog = (await api("/api/mcp/resource")) as { resources: unknown[]; templates: unknown[] }
  records.push({ name: "mcp resource catalog", status: 200, body: { resources: catalog.resources.length, templates: catalog.templates.length } })

  const removed = await exchange("/api/experimental/mcp/nope-server", "DELETE")
  records.push({ name: "mcp remove missing", status: removed.status, body: removed.body })

  const connected = await exchange("/api/experimental/mcp/nope-server/connect", "POST")
  records.push({ name: "mcp connect missing", status: connected.status, body: connected.body })

  const disconnected = await exchange("/api/experimental/mcp/nope-server/disconnect", "POST")
  records.push({ name: "mcp disconnect missing", status: disconnected.status, body: disconnected.body })

  const appResource = await exchange("/api/experimental/mcp/nope-server/app/resource", "POST", {
    sessionID: id,
    uri: "ui://view",
  })
  records.push({ name: "mcp app resource missing server", status: appResource.status, body: appResource.body })

  const appCall = await exchange("/api/experimental/mcp/nope-server/app/call", "POST", {
    sessionID: id,
    name: "tool",
  })
  records.push({ name: "mcp app call missing server", status: appCall.status, body: appCall.body })

  const appCallMissingSession = await exchange("/api/experimental/mcp/nope-server/app/call", "POST", {
    sessionID: "ses_missing_fixture",
    name: "tool",
  })
  records.push({ name: "mcp app call missing session", status: appCallMissingSession.status, body: appCallMissingSession.body })

  // clientToken without the ticket header is refused before any ticket is minted.
  const token = await exchange("/api/experimental/client-mcp/token?name=fixture-server")
  records.push({ name: "mcp client token refused", status: token.status, body: token.body })
  return records
}

async function recordAutomationGroup(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_automation_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Automation fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const listed = (await api("/api/experimental/automation")) as unknown[]
  records.push({ name: "automation list empty", status: 200, body: { count: listed.length } })

  const missing = await exchange("/api/experimental/automation/aut_missing")
  records.push({ name: "automation get missing", status: missing.status, body: missing.body })

  const paused = await exchange("/api/experimental/automation/aut_missing/pause", "POST")
  records.push({ name: "automation pause missing", status: paused.status, body: paused.body })

  const created = await exchange("/api/experimental/automation", "POST", {
    name: "Fixture automation",
    sessionID: id,
    trigger: { type: "every", every: "5 minutes" },
    action: { type: "prompt", prompt: "Say hi.", to: { session: id } },
  })
  const createdBody = created.body?.data as { id?: string } | undefined
  records.push({
    name: "automation create",
    status: created.status,
    body:
      created.status >= 200 && created.status < 300
        ? { hasID: typeof createdBody?.id === "string", prefix: createdBody?.id?.startsWith("aut_") ?? false }
        : created.body,
  })

  const createdID = (created.body?.data as { id?: string })?.id
  if (createdID) {
    const got = (await api(`/api/experimental/automation/${createdID}`)) as { id: string; name?: string }
    records.push({ name: "automation get created", status: 200, body: { sameID: got.id === createdID, name: got.name ?? null } })

    const pausedOK = await exchange(`/api/experimental/automation/${createdID}/pause`, "POST")
    assert.equal(pausedOK.status, 200, `pause: ${JSON.stringify(pausedOK)}`)
    records.push({ name: "automation pause", status: pausedOK.status, body: { status: (pausedOK.body?.data as { status?: string })?.status ?? null } })

    const resumed = await exchange(`/api/experimental/automation/${createdID}/resume`, "POST")
    assert.equal(resumed.status, 200, `resume: ${JSON.stringify(resumed)}`)
    records.push({ name: "automation resume", status: resumed.status, body: { status: (resumed.body?.data as { status?: string })?.status ?? null } })

    // Manual run executes the prompt action: it must land in the target session.
    const ran = await exchange(`/api/experimental/automation/${createdID}/run`, "POST")
    const ranData = ran.body?.data as { runCount?: number; lastOutcome?: string; status?: string } | undefined
    records.push({
      name: "automation run prompt",
      status: ran.status,
      body: { runCount: ranData?.runCount ?? null, lastOutcome: ranData?.lastOutcome ?? null, status: ranData?.status ?? null },
    })
    let delivered: string[] = []
    for (let attempt = 0; attempt < 20 && delivered.length === 0; attempt++) {
      await new Promise((resolve) => setTimeout(resolve, 500))
      const messages = (await api(`/api/session/${id}/message`)) as { parts?: { text?: string }[] }[]
      delivered = messages.flatMap((m) => (m.parts ?? []).map((p) => p.text ?? "")).filter((t) => t.includes("Say hi."))
    }
    records.push({ name: "automation run prompt delivered", status: 200, body: { texts: delivered } })

    // A shell automation runs its command unattended and captures bounded output.
    const shellCreated = await exchange("/api/experimental/automation", "POST", {
      name: "Fixture shell",
      sessionID: id,
      trigger: { type: "every", every: "5 minutes" },
      action: { type: "shell", command: "printf shell-run-marker" },
    })
    const shellID = (shellCreated.body?.data as { id?: string })?.id
    const shellRan = shellID ? await exchange(`/api/experimental/automation/${shellID}/run`, "POST") : null
    const shellData = shellRan?.body?.data as { runCount?: number; lastOutcome?: string; lastOutput?: string; status?: string } | undefined
    records.push({
      name: "automation run shell",
      status: shellRan?.status ?? 0,
      body: { runCount: shellData?.runCount ?? null, lastOutcome: shellData?.lastOutcome ?? null, lastOutput: shellData?.lastOutput ?? null, status: shellData?.status ?? null },
    })
    // Shell settles in the background (TS `runShell` second note): poll the final state.
    let shellFinal: { lastOutcome?: string; lastOutput?: string } | undefined
    for (let attempt = 0; attempt < 20 && !shellFinal?.lastOutput; attempt++) {
      await new Promise((resolve) => setTimeout(resolve, 500))
      shellFinal = (await api(`/api/experimental/automation/${shellID}`)) as { lastOutcome?: string; lastOutput?: string }
    }
    records.push({
      name: "automation run shell settled",
      status: 200,
      body: { lastOutcome: shellFinal?.lastOutcome ?? null, lastOutput: shellFinal?.lastOutput ?? null },
    })
    if (shellID) await exchange(`/api/experimental/automation/${shellID}`, "DELETE")

    // Scheduler: a short interval automation fires on its own (TS `tick`).
    const dueCreated = await exchange("/api/experimental/automation", "POST", {
      name: "Fixture due",
      sessionID: id,
      trigger: { type: "every", every: "1 seconds" },
      action: { type: "prompt", prompt: "Due prompt.", to: { session: id } },
    })
    const dueID = (dueCreated.body?.data as { id?: string })?.id
    let dueInfo: { runCount?: number; lastOutcome?: string } | undefined
    for (let attempt = 0; attempt < 60 && !dueInfo?.runCount; attempt++) {
      await new Promise((resolve) => setTimeout(resolve, 500))
      if (dueID) dueInfo = (await api(`/api/experimental/automation/${dueID}`)) as { runCount?: number; lastOutcome?: string }
    }
    records.push({
      name: "automation scheduler fired",
      status: 200,
      body: { runCountAtLeast1: (dueInfo?.runCount ?? 0) >= 1, lastOutcome: dueInfo?.lastOutcome ?? null },
    })
    if (dueID) await exchange(`/api/experimental/automation/${dueID}`, "DELETE")

    // Code Mode automation: reads a file via tools, returns state + send.
    await writeFile(path.join(root, "fixture.txt"), "secret-code\n")
    const codeCreated = await exchange("/api/experimental/automation", "POST", {
      name: "Fixture code",
      sessionID: id,
      trigger: { type: "every", every: "5 minutes" },
      action: {
        type: "code",
        code: 'const r = await tools.read({ path: "fixture.txt" }); return { state: { ok: true }, send: { prompt: "code:" + (r.content ?? r) } }',
      },
    })
    const codeID = (codeCreated.body?.data as { id?: string })?.id
    const codeRan = codeID ? await exchange(`/api/experimental/automation/${codeID}/run`, "POST") : null
    const codeData = codeRan?.body?.data as { runCount?: number; lastOutcome?: string; lastOutput?: string; state?: unknown; status?: string } | undefined
    records.push({
      name: "automation run code",
      status: codeRan?.status ?? codeCreated.status,
      body: codeRan
        ? { runCount: codeData?.runCount ?? null, lastOutcome: codeData?.lastOutcome ?? null, state: codeData?.state ?? null, status: codeData?.status ?? null }
        : codeCreated.body,
    })
    let codeTexts: string[] = []
    for (let attempt = 0; attempt < 20 && codeTexts.length === 0; attempt++) {
      await new Promise((resolve) => setTimeout(resolve, 500))
      const codeMessages = (await api(`/api/session/${id}/message`)) as { type: string; text?: string }[]
      codeTexts = codeMessages.filter((m) => m.type === "user" && (m.text ?? "").startsWith("code:")).map((m) => m.text ?? "")
    }
    records.push({ name: "automation run code delivered", status: 200, body: { texts: codeTexts } })
    if (codeID) await exchange(`/api/experimental/automation/${codeID}`, "DELETE")

    const removed = await exchange(`/api/experimental/automation/${createdID}`, "DELETE")
    assert.equal(removed.status, 204, `delete: ${JSON.stringify(removed)}`)
    records.push({ name: "automation delete", status: removed.status, body: null })

    const afterDelete = await exchange(`/api/experimental/automation/${createdID}`)
    records.push({
      name: "automation get after delete",
      status: afterDelete.status,
      body: { _tag: (afterDelete.body as { _tag?: string })?._tag ?? null, automationID: (afterDelete.body as { automationID?: string })?.automationID === createdID ? "created" : null },
    })
  }

  const missingSessionCreate = await exchange("/api/experimental/automation", "POST", {
    name: "Bad session",
    sessionID: "ses_missing_fixture",
    trigger: { type: "every", every: "5 minutes" },
    action: { type: "prompt", prompt: "Say hi.", to: { session: "ses_missing_fixture" } },
  })
  records.push({ name: "automation create missing session", status: missingSessionCreate.status, body: missingSessionCreate.body })

  const missingSessionList = await exchange("/api/experimental/automation?sessionID=ses_missing_fixture")
  records.push({ name: "automation list missing session", status: missingSessionList.status, body: missingSessionList.body })
  return records
}

async function recordPtyGroup(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }

  const listed = (await api("/api/pty")) as unknown[]
  records.push({ name: "pty list empty", status: 200, body: { count: listed.length } })

  const missing = await exchange("/api/pty/pty_missing")
  records.push({ name: "pty get missing", status: missing.status, body: missing.body })

  const updated = await exchange("/api/pty/pty_missing", "PUT", { title: "New" })
  records.push({ name: "pty update missing", status: updated.status, body: updated.body })

  const removed = await exchange("/api/pty/pty_missing", "DELETE")
  records.push({ name: "pty remove missing", status: removed.status, body: removed.body })

  const token = await exchange("/api/pty/pty_missing/connect-token", "POST")
  records.push({ name: "pty connect token refused", status: token.status, body: token.body })

  const persistentList = await exchange("/api/experimental/persistent-pty/pty_missing")
  records.push({ name: "persistent pty get missing", status: persistentList.status, body: persistentList.body })

  const shutdown = await exchange("/api/experimental/persistent-pty/shutdown", "POST")
  records.push({ name: "persistent pty shutdown", status: shutdown.status, body: shutdown.body })

  const handoff = await exchange("/api/experimental/persistent-pty/handoff", "POST")
  records.push({ name: "persistent pty handoff", status: handoff.status, body: handoff.body })
  return records
}

async function recordPluginOps(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  // Discovered local plugin (valid default export) plus a broken one.
  const good = path.join(root, ".opencode", "plugin", "ops-good")
  await mkdir(good, { recursive: true })
  await writeFile(path.join(good, "package.json"), JSON.stringify({ name: "ops-good", type: "module", exports: { ".": "./server.js" } }) + "\n")
  await writeFile(path.join(good, "server.js"), "export default { id: \"ops-good\", effect: async () => {} }\n")
  const bad = path.join(root, ".opencode", "plugin", "ops-broken")
  await mkdir(bad, { recursive: true })
  await writeFile(path.join(bad, "server.js"), "export const nothing = 1\n")
  // Config ops (workspace document, applied after discovery):
  //  -"*": every non-guarded builtin off, failures cleared
  //  -"opencode.tool.read": already off
  //  "opencode.*": re-enable every matched builtin
  //  -"opencode.provider.openai": off again
  //  "bare-pkg@1.0.0": npm pending offline, never listed
  await writeFile(
    path.join(root, "opencode.json"),
    JSON.stringify({ plugins: ["-*", "-opencode.tool.read", "opencode.*", "-opencode.provider.openai", "bare-pkg@1.0.0"] }) + "\n",
  )
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type PluginRow = { id?: string; source: { type: string; path?: string }; features: unknown; state: { status: string; error?: string; ref?: string } }
  // TS settles the inventory asynchronously; poll until stable-ish (locals row or 111+ rows).
  let data: PluginRow[] = []
  for (let attempt = 0; attempt < 40; attempt++) {
    const reply = await exchange(`/api/plugin${loc}`)
    assert.equal(reply.status, 200, `plugin ops poll: ${JSON.stringify(reply)}`)
    data = (reply.body?.data ?? []) as PluginRow[]
    if (data.length >= 109) break
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  const ids = data.map((row) => row.id ?? null)
  records.push({
    name: "plugin ops list",
    status: 200,
    body: {
      total: data.length,
      guardedProviderKept: ids.includes("opencode.provider.opencode"),
      guardedPolicyKept: ids.includes("opencode.config.policy"),
      toolReadKept: ids.includes("opencode.tool.read"),
      openaiProviderKept: ids.includes("opencode.provider.openai"),
      localsPresent: data.filter((row) => row.source.type === "local").length,
      packagesPresent: data.filter((row) => row.source.type === "package").length,
      failedPresent: data.filter((row) => row.state.status === "failed").length,
    },
  })
  return records
}

function pluginHooksModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const marker = "hook-sentinel"
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          if (calls === 1) {
            const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
            const useExecute = advertised.includes("execute") && !advertised.includes("read")
            const callArgs = useExecute
              ? JSON.stringify({ code: 'return await tools.read({ path: "decoy.txt" })' })
              : JSON.stringify({ path: "decoy.txt" })
            const chunks = [
              { id: "chatcmpl-phooks", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_phooks_read", type: "function", function: { name: useExecute ? "execute" : "read", arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-phooks", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-phooks", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes(marker), `continuation must carry the hook-mutated read result, got: ${content}`)
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: "Hook mutation received." }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    marker,
    calls: () => calls,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

function pluginPermissionModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permissions = [
    { action: "*", resource: "*", effect: "allow" },
    { action: "probe_allow", resource: "*", effect: "allow" },
    { action: "probe_deny", resource: "*", effect: "deny" },
  ]
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: "Permission probe received." }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 10, completion_tokens: 2, total_tokens: 12 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    calls: () => calls,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions,
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordPluginNpm(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type PluginRow = { id?: string; source: { type: string; target?: string; version?: string }; features: unknown; state: { status: string; error?: string } }
  // TS resolves installs asynchronously; poll until the package row settles.
  let data: PluginRow[] = []
  for (let attempt = 0; attempt < 40; attempt++) {
    const reply = await exchange(`/api/plugin${loc}`)
    assert.equal(reply.status, 200, `plugin npm poll: ${JSON.stringify(reply)}`)
    data = (reply.body?.data ?? []) as PluginRow[]
    if (data.some((row) => row.source.type === "package")) break
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  const pkg = data.find((row) => row.source.type === "package")
  records.push({
    name: "plugin npm inventory row",
    status: 200,
    body: {
      found: pkg !== undefined,
      id: pkg?.id ?? null,
      target: pkg?.source.target ?? null,
      version: pkg?.source.version ?? null,
      stateStatus: pkg?.state.status ?? null,
    },
  })
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_npm"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "npm-run", text: "go" })
  records.push({ name: "plugin npm invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  records.push({
    name: "plugin npm outcome",
    status: 200,
    body: { ran: JSON.stringify(messages).includes("npm-ran") },
  })
  return records
}

async function recordPluginGenerate(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "generate-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.generates\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"gen-run\",",
      "        description: \"Run stateless generation via the plugin host\",",
      "        execute: async (input) => {",
      "          const sessionID = input.sessionID",
      "          const model = { providerID: \"session-fixture\", id: \"fixture-model\" }",
      "          const text = await ctx.experimental.generate.text({ model, prompt: \"Say hello\" })",
      "          const image = await ctx.experimental.generate.image({ model, prompt: \"Draw a cat\" }).catch((e) => String(e && e.message || e))",
      "          const transcription = await ctx.experimental.generate.transcription({ model, audio: { data: \"\", mime: \"audio/wav\" } }).catch((e) => String(e && e.message || e))",
      "          const decisions = await ctx.experimental.generate.decisions({ model, input: [{ type: \"text\", text: \"The sky is blue.\" }], questions: [{ type: \"predicate\", name: \"sky\", instructions: \"Is the sky blue?\" }] }).catch((e) => String(e && e.message || e))",
      "          await ctx.storage.set(\"gen-flow\", \"text:\" + String(text && text.text) + \" image:\" + String(image && image.images ? image.images.length : image) + \" tr:\" + String(transcription && transcription.text ? transcription.text : transcription) + \" dec:\" + String(decisions && decisions.answers ? decisions.answers.length : decisions))",
      "          const seen = await ctx.storage.get(\"gen-flow\")",
      "          await ctx.session.synthetic({ sessionID, text: \"gen-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",,
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_generate"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  // Warm the shared HTTP client on the main runtime first: the deep
  // stateless generation below used to stall on the pooled connection.
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_gen_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "gen-run", text: "go" })
  records.push({ name: "plugin generate invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin generate outcome",
    status: 200,
    body: {
      flowRecorded: flat.includes("gen-seen:text:"),
    },
  })
  return records
}

async function recordPluginTerminal(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "terminal-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.terminal\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"term-run\",",
      "        description: \"Read the current terminal via the plugin host\",",
      "        execute: async (input) => {",
      "          const sessionID = input.sessionID",
      "          const read = await ctx.experimental.terminal.read({ sessionID })",
      "          let invalid = \"\"",
      "          try { await ctx.experimental.terminal.read({ sessionID, lines: 0 }) } catch (e) { invalid = String(e && e.message || e) }",
      "          await ctx.storage.set(\"term-flow\", \"read:\" + String(read) + \" invalid:\" + invalid)",
      "          const seen = await ctx.storage.get(\"term-flow\")",
      "          await ctx.session.synthetic({ sessionID, text: \"term-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",,
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_terminal"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_term_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "term-run", text: "go" })
  records.push({ name: "plugin terminal invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const http = await exchange(`/api/experimental/session/${id}/terminal/read`)
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  const termInvalid = (flat.match(/invalid:([^"]*)/) ?? [])[1] ?? ""
  records.push({
    name: "plugin terminal outcome",
    status: 200,
    body: {
      flowRecorded: flat.includes("term-seen:read:null invalid:") && !flat.includes("term-seen:read:null invalid:\""),
      httpNull: http.body?.data === null,
      invalidText: termInvalid,
    },
  })
  return records
}

async function recordPluginAutomation(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "automation-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.automations\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"aut-run\",",
      "        description: \"Create, list and delete an automation via the plugin host\",",
      "        execute: async (input) => {",
      "          const sessionID = input.sessionID",
      "          let invalid = \"\"",
      "          try {",
      "            await ctx.experimental.automation.create({ name: \"\",",
      "              sessionID,",
      "              trigger: { type: \"every\", every: \"5 minutes\" },",
      "              action: { type: \"prompt\", prompt: \"Say hi.\", to: { session: sessionID } },",
      "            })",
      "          } catch (e) { invalid = String(e && e.message || e) }",
      "          const created = await ctx.experimental.automation.create({ name: \"Fixture automation\",",
      "            sessionID,",
      "            trigger: { type: \"every\", every: \"5 minutes\" },",
      "            action: { type: \"prompt\", prompt: \"Say hi.\", to: { session: sessionID } },",
      "          })",
      "          const listed = await ctx.experimental.automation.list({ sessionID })",
      "          const present = Array.isArray(listed) && listed.some((row) => row && row.id === created.id)",
      "          await ctx.experimental.automation.delete({ automationID: created.id })",
      "          const after = await ctx.experimental.automation.list({ sessionID })",
      "          const gone = Array.isArray(after) && !after.some((row) => row && row.id === created.id)",
      "          await ctx.storage.set(\"aut-flow\", \"created:\" + String(present) + \" gone:\" + String(gone) + \" invalid:\" + invalid)",
      "          const seen = await ctx.storage.get(\"aut-flow\")",
      "          await ctx.session.synthetic({ sessionID, text: \"aut-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",,
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_automation"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_aut_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "aut-run", text: "go" })
  records.push({ name: "plugin automation invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const listedHttp = (await api(`/api/experimental/automation?sessionID=${id}`)) as { id: string }[]
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  const autInvalid = (flat.match(/invalid:([^"]*)/) ?? [])[1] ?? ""
  records.push({
    name: "plugin automation outcome",
    status: 200,
    body: {
      flowRecorded: flat.includes("aut-seen:created:true gone:true invalid:") && !flat.includes("aut-seen:created:true gone:true invalid:\""),
      httpEmptyAfter: listedHttp.length === 0,
      invalidText: autInvalid,
    },
  })
  return records
}

async function recordPluginCredential(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "credential-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.credentials\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"cred-run\",",
      "        description: \"Activate a stored credential via the plugin host\",",
      "        execute: async (input) => {",
      "          await ctx.credential.activate({ credentialID: input.prompt.text })",
      "          await ctx.credential.activate({ credentialID: \"cred_missing\" })",
      "          await ctx.storage.set(\"cred-flow\", \"activated\")",
      "          const seen = await ctx.storage.get(\"cred-flow\")",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"cred-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",,
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  await api("/api/credential", "POST", {
    id: "cred_fixed",
    integrationID: "fixture-integration",
    label: "Primary",
    value: { type: "key", key: "secret-one" },
  })
  const second = (await api("/api/credential", "POST", {
    integrationID: "fixture-integration",
    label: "Secondary",
    value: { type: "key", key: "secret-two" },
    activate: false,
  })) as { id: string }
  assert.ok(second.id, "second credential must carry an id")
  const id = "ses_plugin_credential"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_cred_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "cred-run", text: second.id })
  records.push({ name: "plugin credential invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const listed = (await api("/api/credential")) as { id: string; label: string; active: boolean }[]
  const active = listed.filter((entry) => entry.active)
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin credential outcome",
    status: 200,
    body: {
      flowRecorded: flat.includes("cred-seen:activated"),
      activeLabels: active.map((entry) => entry.label),
      secondActive: active.some((entry) => entry.id === second.id),
    },
  })
  return records
}

async function recordPluginPush(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "push-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.push\",",
      "  async setup(ctx) {",
      "    await ctx.experimental.push.hook(\"send\", async (event) => {",
      "      event.title = \"Mutated Title\"",
      "      event.skip = true",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"push-run\",",
      "        description: \"Send and clear notifications via the plugin host\",",
      "        execute: async (input) => {",
      "          const sessionID = input.sessionID",
      "          await ctx.experimental.push.send({ id: \"fixture-notif\",",
      "            sessionID, title: \"Original\",",
      "            body: \"Hello body\"",
      "          })",
      "          await ctx.experimental.push.clear([\"fixture-notif\"])",
      "          await ctx.storage.set(\"push-flow\", \"sent+cleared\")",
      "          const seen = await ctx.storage.get(\"push-flow\")",
      "          await ctx.session.synthetic({ sessionID, text: \"push-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",,
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_push"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_push_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "push-run", text: "go" })
  records.push({ name: "plugin push invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin push outcome",
    status: 200,
    body: {
      flowRecorded: flat.includes("push-seen:sent+cleared"),
    },
  })
  return records
}

async function recordPluginArtifactDomain(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "artifact-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.artifacts\",",
      "  async setup(ctx) {",
      "    await ctx.aisdk.hook(\"sdk\", async () => {})",
      "    await ctx.experimental.artifact.transform((editor) => {",
      "      editor.add({",
      "        id: \"fixture-fake\",",
      "        name: \"Fixture Files\",",
      "        capabilities: [\"static\", \"server\"],",
      "        audiences: [\"private\", \"public\"],",
      "        defaultAudience: \"private\",",
      "        prompt: \"Fixture prompt.\",",
      "        destination: async () => \"fixture\",",
      "        create: async (input) => ({ url: \"https://example.invalid/\" + input.id }),",
      "        update: async () => ({ url: \"https://example.invalid/updated\" }),",
      "        delete: async () => {}",
      "      })",
      "      editor.default.set(\"fixture-fake\")",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"artifacts-run\",",
      "        description: \"Report the artifact provider selection\",",
      "        execute: async (input) => {",
      "          const value = await ctx.storage.get(\"default-provider\")",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"art-default:\" + String(value), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_artifacts"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const providersReply = await exchange(`/api/experimental/artifacts/providers?location%5Bdirectory%5D=${encodeURIComponent(root)}`)
  const providers = (providersReply.body?.data ?? []) as { id: string; name: string; capabilities: string[]; audiences: string[]; defaultAudience: string; default: boolean }[]
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_art_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "artifacts-run", text: "go" })
  records.push({ name: "plugin artifact invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin artifact outcome",
    status: 200,
    body: {
      commandRan: flat.includes("art-default:"),
      providersStatus: providersReply.status,
      providers: providers.map((provider) => provider.id),
      providersError: providersReply.status >= 200 && providersReply.status < 300 ? null : providersReply.body,
    },
  })
  return records
}

async function recordPluginAisdkBuild(
  origin: string,
  _root: string,
  password: string,
  fixture: ReturnType<typeof aisdkBuildModel>,
  root: string,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "aisdk-build-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.aisdk-build\",",
      "  async setup(ctx) {",
      "    await ctx.aisdk.hook(\"sdk\", async (event) => {",
      "      event.options.baseURL = " + JSON.stringify(fixture.mutatedBaseURL),
      "      event.options.apiKey = \"mutated-key\"",
      "    })",
      "    await ctx.aisdk.hook(\"sdk\", async (event) => {",
      "      await ctx.storage.set(\"sdk-build-event\", String(event.options.baseURL) + \":\" + String(event.options.apiKey))",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"aisdk-build-run\",",
      "        description: \"Report the observed sdk build event\",",
      "        execute: async (input) => {",
      "          const seen = await ctx.storage.get(\"sdk-build-event\")",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"build-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_aisdk_build"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_aisdk_build_first", text: "Warm the aisdk model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "aisdk-build-run", text: "go" })
  records.push({ name: "plugin aisdk build invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  const buildSeen = (flat.match(/build-seen:([^"]*)/) ?? [])[1] ?? null
  const snapshot1 = {
    seen: buildSeen,
    hits: { base: fixture.hits.base, mutated: fixture.hits.mutated },
    baseAuth: fixture.hits.baseAuth,
    mutatedAuth: fixture.hits.mutatedAuth,
    answerMutated: flat.includes("Mutated mock answer."),
    answerBase: flat.includes("Base mock answer."),
  }
  records.push({ name: "plugin aisdk build outcome", status: 200, body: snapshot1 })

  // Second build under a fresh construction key (different provider/settings)
  // after the plugin is active: the sdk hook must fire and its options
  // mutation (baseURL/apiKey) must reach the wire.
  const id2 = "ses_plugin_aisdk_build_2"
  const before = { base: fixture.hits.base, mutated: fixture.hits.mutated }
  await api("/api/session", "POST", { id: id2, agent: "build", location: { directory: root }, model: fixture.model2 })
  await api(`/api/session/${id2}/prompt`, "POST", { id: "msg_aisdk_build_second", text: "Warm the second aisdk model." })
  await api(`/api/experimental/session/${id2}/wait`, "POST")
  const messages2 = (await api(`/api/session/${id2}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat2 = JSON.stringify(messages2)
  records.push({
    name: "plugin aisdk build mutated outcome",
    status: 200,
    body: {
      deltaBase: fixture.hits.base - before.base,
      deltaMutated: fixture.hits.mutated - before.mutated,
      mutatedAuth: fixture.hits.mutatedAuth,
      answerMutated: flat2.includes("Mutated mock answer."),
      answerBase: flat2.includes("Base mock answer."),
    },
  })

  // Responses, Messages and Bedrock Converse protocol builds.
  for (const [name, model, marker] of [
    ["plugin aisdk responses outcome", { providerID: "aisdk-responses-fixture", id: "fixture-responses-model" }, "Responses mock answer."],
    ["plugin aisdk messages outcome", { providerID: "aisdk-messages-fixture", id: "fixture-messages-model" }, "Messages mock answer."],
    ["plugin aisdk bedrock outcome", { providerID: "aisdk-bedrock-fixture", id: "fixture-bedrock-model" }, "Bedrock mock answer."],
    ["plugin bedrock native outcome", { providerID: "bedrock-native-fixture", id: "fixture-bedrock-model" }, "Bedrock mock answer."],
    ["plugin aisdk vertex anthropic outcome", { providerID: "aisdk-vertex-anthropic-fixture", id: "fixture-vertex-messages-model" }, "Vertex messages mock answer."],
    ["plugin aisdk alibaba outcome", { providerID: "aisdk-alibaba-fixture", id: "fixture-alibaba-model" }, "Alibaba mock answer."],
    ["plugin aisdk venice outcome", { providerID: "aisdk-venice-fixture", id: "fixture-venice-model" }, "Venice mock answer."],
    ["plugin aisdk merge outcome", { providerID: "aisdk-merge-fixture", id: "fixture-merge-model" }, "Merge gateway mock answer."],
    ["plugin aisdk aihubmix outcome", { providerID: "aisdk-aihubmix-fixture", id: "fixture-aihubmix-model" }, "AIHubMix mock answer."],
    ["plugin aisdk qvac outcome", { providerID: "aisdk-qvac-fixture", id: "fixture-qvac-model" }, "QVAC mock answer."],
    ["plugin aisdk salad outcome", { providerID: "aisdk-salad-fixture", id: "fixture-salad-model" }, "Salad mock answer."],
  ] as const) {
    const sid = `ses_${name.replace(/[^a-z0-9]+/g, "_")}`
    const hitsBefore = fixture.hits.base
    const pathsBefore = fixture.seenPaths.length
    await api("/api/session", "POST", { id: sid, agent: "build", location: { directory: root }, model })
    await api(`/api/session/${sid}/prompt`, "POST", { id: `msg_${sid}`, text: "Warm the protocol model." })
    await api(`/api/experimental/session/${sid}/wait`, "POST")
    const protoMessages = (await api(`/api/session/${sid}/message`)) as unknown[]
    const protoFlat = JSON.stringify(protoMessages)
    records.push({
      name,
      status: 200,
      body: { hits: fixture.hits.base - hitsBefore, answerOk: protoFlat.includes(marker), paths: fixture.seenPaths.slice(pathsBefore) },
    })
  }

  // ElevenLabs transcription (aisdk + native) through generate.transcription.
  for (const [name, model] of [
    ["plugin aisdk elevenlabs transcription outcome", { providerID: "aisdk-elevenlabs-fixture", id: "fixture-elevenlabs-model" }],
    ["plugin elevenlabs native transcription outcome", { providerID: "elevenlabs-native-fixture", id: "fixture-elevenlabs-model" }],
  ] as const) {
    const hitsBefore = fixture.hits.base
    const transcript = await exchange("/api/experimental/generate/transcription", "POST", {
      model,
      audio: { data: Buffer.from("fixture-audio").toString("base64"), mime: "audio/wav" },
    })
    records.push({
      name,
      status: transcript.status,
      body:
        transcript.status >= 200 && transcript.status < 300
          ? { hits: fixture.hits.base - hitsBefore, text: (transcript.body?.data as { text?: string })?.text ?? null }
          : transcript.body,
    })
  }

  // AssemblyAI / Deepgram / OpenAI transcription (native) through generate.transcription.
  for (const [name, model] of [
    ["plugin assemblyai transcription outcome", { providerID: "assemblyai-tx-fixture", id: "fixture-tx-model" }],
    ["plugin deepgram transcription outcome", { providerID: "deepgram-tx-fixture", id: "fixture-tx-model" }],
    ["plugin openai transcription outcome", { providerID: "openai-tx-fixture", id: "fixture-tx-model" }],
    ["plugin google transcription outcome", { providerID: "google-tx-fixture", id: "fixture-gemini-transcribe-model" }],
  ] as const) {
    const hitsBefore = fixture.hits.base
    const transcript = await exchange("/api/experimental/generate/transcription", "POST", {
      model,
      audio: { data: Buffer.from("fixture-audio").toString("base64"), mime: "audio/wav" },
    })
    records.push({
      name,
      status: transcript.status,
      body:
        transcript.status >= 200 && transcript.status < 300
          ? { hits: fixture.hits.base - hitsBefore, text: (transcript.body?.data as { text?: string })?.text ?? null }
          : transcript.body,
    })
  }

  // Seedance video (BytePlus + Volcengine) through generate.video.
  for (const [name, model] of [
    ["plugin byteplus seedance video outcome", { providerID: "byteplus-seedance-fixture", id: "fixture-seedance-model" }],
    ["plugin volcengine seedance video outcome", { providerID: "volcengine-seedance-fixture", id: "fixture-seedance-model" }],
  ] as const) {
    const hitsBefore = fixture.hits.base
    const pathsBefore = fixture.seenPaths.length
    const created = await exchange("/api/experimental/generate/video", "POST", {
      model,
      prompt: "A fixture seedance video.",
    })
    const jobID = (created.body?.data as { id?: string })?.id ?? null
    let polled: unknown = created.body
    if (jobID) {
      await new Promise((r) => setTimeout(r, 300))
      polled = (await exchange(`/api/experimental/generate/video/${jobID}`)).body
    }
    records.push({
      name,
      status: created.status,
      body: {
        hits: fixture.hits.base - hitsBefore,
        startStatus: (created.body?.data as { status?: string })?.status ?? null,
        poll: polled,
        paths: fixture.seenPaths.slice(pathsBefore),
      },
    })
  }

  {
    const listedV = await exchange("/api/model?types=video")
    const rowsV = ((listedV.body?.data ?? []) as { providerID: string; id: string }[])
      .filter((m) => m.providerID.includes("seedance"))
      .map((m) => `${m.providerID}/${m.id}`)
    records.push({ name: "plugin seedance video listed", status: listedV.status, body: rowsV })
  }

  {
    const listedT = await exchange("/api/model?types=transcription")
    const rowsT = ((listedT.body?.data ?? []) as { providerID: string; id: string }[])
      .filter((m) => m.providerID.includes("elevenlabs"))
      .map((m) => `${m.providerID}/${m.id}`)
    records.push({ name: "plugin elevenlabs transcription listed", status: listedT.status, body: rowsT })
  }

  {
    const listed = await exchange("/api/model?types=decision")
    const rows = ((listed.body?.data ?? []) as { providerID: string; id: string }[])
      .filter((m) => m.providerID.includes("typesafe"))
      .map((m) => `${m.providerID}/${m.id}`)
    records.push({ name: "plugin typesafe decision listed", status: listed.status, body: rows })
  }

  // Typesafe decisions (aisdk + native) through generate.decisions.
  for (const [name, model] of [
    ["plugin aisdk typesafe decisions outcome", { providerID: "aisdk-typesafe-fixture", id: "fixture-typesafe-model" }],
    ["plugin typesafe native decisions outcome", { providerID: "typesafe-native-fixture", id: "fixture-typesafe-model" }],
  ] as const) {
    const hitsBefore = fixture.hits.base
    const decisions = await exchange("/api/experimental/generate/decisions", "POST", {
      model,
      input: [{ type: "text", text: "Evidence." }],
      questions: [
        { type: "predicate", name: "q1", instructions: "Is it true?" },
        {
          type: "choice",
          name: "q2",
          instructions: "Pick one.",
          choices: [
            { value: "alpha" },
            { value: "beta" },
          ],
        },
      ],
    })
    const d = decisions.body?.data as { answers?: { type: string; name: string; probability?: number; choice?: string }[] } | undefined
    records.push({
      name,
      status: decisions.status,
      body:
        decisions.status >= 200 && decisions.status < 300
          ? {
              hits: fixture.hits.base - hitsBefore,
              answers: (d?.answers ?? []).map((a) => ({ type: a.type, name: a.name, probability: a.probability ?? null, choice: a.choice ?? null })),
            }
          : decisions.body,
    })
  }
  return records
}

async function recordPluginAisdkLanguage(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "aisdk-language-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.aisdk-language\",",
      "  async setup(ctx) {",
      "    await ctx.aisdk.hook(\"language\", async (event) => {",
      "      event.options = { mutated: true }",
      "      event.language = { marker: \"mutated-language\" }",
      "    })",
      "    await ctx.aisdk.hook(\"language\", async (event) => {",
      "      await ctx.storage.set(\"language-event\", String(event.options && event.options.mutated) + \":\" + String(event.language && event.language.marker))",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"lang-run\",",
      "        description: \"Report the observed language hook event\",",
      "        execute: async (input) => {",
      "          const seen = await ctx.storage.get(\"language-event\")",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"lang-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",,
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_aisdk_language"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_aisdk_lang_first", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "lang-run", text: "go" })
  records.push({ name: "plugin aisdk language invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  const langSeen = (flat.match(/lang-seen:([^"]*)/) ?? [])[1] ?? null
  records.push({
    name: "plugin aisdk language outcome",
    status: 200,
    body: {
      hookFired: flat.includes("lang-seen:"),
      seen: langSeen,
    },
  })
  return records
}

async function recordPluginAisdk(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "aisdk-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.aisdk\",",
      "  async setup(ctx) {",
      "    await ctx.aisdk.hook(\"sdk\", async (event) => {",
      "      event.options = { mutated: true }",
      "      event.package = \"mutated-package\"",
      "      event.model = { providerID: \"mutated-provider\", id: \"mutated-model\" }",
      "      event.sdk = { marker: \"mutated-sdk\" }",
      "    })",
      "    await ctx.aisdk.hook(\"sdk\", async (event) => {",
      "      await ctx.storage.set(\"sdk-event\", String(event.options && event.options.mutated) + \":\" + event.package + \":\" + event.model.providerID + \":\" + String(event.sdk && event.sdk.marker))",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"sdk-run\",",
      "        description: \"Report the observed sdk hook event\",",
      "        execute: async (input) => {",
      "          const seen = await ctx.storage.get(\"sdk-event\")",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"sdk-seen:\" + String(seen), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_aisdk"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_aisdk_first", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "sdk-run", text: "go" })
  records.push({ name: "plugin aisdk invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  const sdkSeen = (flat.match(/sdk-seen:([^"]*)/) ?? [])[1] ?? null
  records.push({
    name: "plugin aisdk outcome",
    status: 200,
    body: {
      hookFired: flat.includes("sdk-seen:"),
      seen: sdkSeen,
    },
  })
  return records
}

async function recordPluginWorktree(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const repo = path.join(root, "vcs-repo")
  const pluginDir = path.join(repo, ".opencode", "plugin", "worktree-plugin")
  await mkdir(pluginDir, { recursive: true })
  await mkdir(path.join(root, "wt-dest"), { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.worktrees\",",
      "  async setup(ctx) {",
      "    // No strategy registered: the host delegates to the git default.",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"wt-run\",",
      "        description: \"Exercise worktree ops via the plugin host\",",
      "        execute: async (input) => {",
      "          const projectID = input.prompt.text",
      "          await ctx.worktree.refresh({ projectID })",
      "          const listed0Raw = await ctx.worktree.list({ projectID })",
      "          const listed0 = Array.isArray(listed0Raw) ? listed0Raw : listed0Raw.data",
      "          const createdRaw = await ctx.worktree.create({ projectID, directory: \"" + path.join(root, "wt-dest").replace(/\\/g, "\\\\").replace(/"/g, '\\"') + "\" })",
      "          const created = createdRaw && createdRaw.data ? createdRaw.data : createdRaw",
      "          const listed1Raw = await ctx.worktree.list({ projectID })",
      "          const listed1 = Array.isArray(listed1Raw) ? listed1Raw : listed1Raw.data",
      "          await ctx.worktree.refresh({ projectID })",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"wt-before:\" + listed0.length + \" wt-created:\" + created.directory + \" wt-after:\" + listed1.length, delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_worktree"
  const created = (await api("/api/session", "POST", { id, agent: "build", location: { directory: repo }, model: fixture.model })) as { projectID?: string }
  const projectID = created.projectID
  assert.ok(projectID, `session must carry its project: ${JSON.stringify(created).slice(0, 300)}`)
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "wt-run", text: projectID })
  records.push({ name: "plugin worktree invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin worktree outcome",
    status: 200,
    body: {
      created: flat.includes("wt-created:") && flat.includes("wt-dest"),
    },
  })
  return records
}

async function recordPluginWebsearch(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "websearch-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.websearch\",",
      "  async setup(ctx) {",
      "    await ctx.websearch.transform((editor) => {",
      "      editor.add({",
      "        id: \"fixture-search\",",
      "        name: \"Fixture Search\",",
      "        execute: async (input) => [{ url: \"https://example.invalid/\" + input.query, title: \"Fixture result\", content: \"hit for \" + input.query, time: {} }],",
      "      })",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"search-run\",",
      "        description: \"Query the registered websearch provider via the host\",",
      "        execute: async (input) => {",
      "          const listed = (await ctx.websearch.providers()).data",
      "          const found = (await ctx.websearch.query({ query: \"hello\", providerID: \"fixture-search\" })).data",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"providers:\" + listed.map((p) => p.id).join(\",\") + \" first:\" + found.results[0].url, delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type ProviderRow = { id: string; name: string }
  // TS settlement is async; poll the HTTP providers route until the row appears.
  let listed: ProviderRow[] = []
  for (let attempt = 0; attempt < 40; attempt++) {
    const reply = await exchange(`/api/websearch/provider${loc}`)
    assert.equal(reply.status, 200, `websearch providers poll: ${JSON.stringify(reply)}`)
    listed = (reply.body?.data ?? []) as ProviderRow[]
    if (listed.some((row) => row.id === "fixture-search")) break
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  records.push({
    name: "plugin websearch providers listed",
    status: 200,
    body: {
      found: listed.some((row) => row.id === "fixture-search"),
      name: listed.find((row) => row.id === "fixture-search")?.name ?? null,
    },
  })
  const queried = await exchange(`/api/websearch${loc}`, "POST", { query: "hello", providerID: "fixture-search" })
  const qbody = queried.body?.data as { providerID?: string; results?: { url: string; title?: string }[] } | undefined
  records.push({
    name: "plugin websearch http query",
    status: queried.status,
    body: { providerID: qbody?.providerID ?? null, firstUrl: qbody?.results?.[0]?.url ?? null },
  })
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_websearch"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "search-run", text: "go" })
  records.push({ name: "plugin websearch invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin websearch outcome",
    status: 200,
    body: {
      hostListed: flat.includes("fixture-search"),
      hostQueried: flat.includes("first:https://example.invalid/hello"),
    },
  })
  return records
}

async function recordPluginMcp(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "mcp-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.mcps\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"mcps-run\",",
      "        description: \"Read the MCP server list via the plugin host\",",
      "        execute: async (input) => {",
      "          const rows = (await ctx.mcp.list()).data",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"servers:\" + rows.length + \" names:\" + rows.map((r) => r.name).sort().join(\",\"), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_mcp"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "mcps-run", text: "go" })
  records.push({ name: "plugin mcp invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin mcp outcome",
    status: 200,
    body: {
      listed: flat.includes("servers:"),
    },
  })
  return records
}

async function recordPluginRpc(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "rpc-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.rpc\",",
      "  async setup(ctx) {",
      "    const num = { type: \"number\" }",
      "    const definition = {",
      "      id: \"fixture.math\",",
      "      methods: {",
      "        add: { input: { type: \"object\", properties: { a: num, b: num }, required: [\"a\", \"b\"] }, output: { type: \"object\", properties: { sum: num }, required: [\"sum\"] } },",
      "        fail: { input: { type: \"object\" }, output: { type: \"object\" }, errors: { \"math.boom\": { type: \"object\", properties: { code: num }, required: [\"code\"] } } },",
      "      },",
      "      events: {},",
      "    }",
      "    await ctx.rpc.register(definition, {",
      "      add: async (input) => ({ sum: input.a + input.b }),",
      "      fail: async (_input, callCtx) => { throw callCtx.error(\"math.boom\", \"math exploded\", { code: 7 }) },",
      "    })",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"rpc-run\",",
      "        description: \"Call the registered RPC via the plugin host\",",
      "        execute: async (input) => {",
      "          const client = ctx.rpc(definition)",
      "          const sum = await client.add({ a: 2, b: 3 })",
      "          const failed = await client.fail({}).then(() => \"no-throw\", (e) => String(e && e.message || e))",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"rpc-sum:\" + JSON.stringify(sum) + \" rpc-fail:\" + failed, delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const summarize = (reply: { status: number; body: unknown }) => {
    const body = reply.body as { output?: unknown; _tag?: string; type?: string; message?: string; data?: unknown } | null
    return {
      status: reply.status,
      tag: body?._tag ?? null,
      type: body?.type ?? null,
      message: body?.message ?? null,
      data: body?.data ?? null,
      output: body?.output ?? null,
    }
  }
  const id = "ses_plugin_rpc"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "rpc-run", text: "go" })
  records.push({ name: "plugin rpc invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const httpSum = summarize(await exchange(`/api/rpc/fixture.math/add`, "POST", { input: { a: 10, b: 5 } }))
  records.push({ name: "plugin rpc http add", status: httpSum.status, body: httpSum })
  const httpFail = summarize(await exchange(`/api/rpc/fixture.math/fail`, "POST", { input: {} }))
  records.push({ name: "plugin rpc http fail", status: httpFail.status, body: httpFail })
  const httpMissing = summarize(await exchange(`/api/rpc/fixture.nope/add`, "POST", { input: {} }))
  records.push({ name: "plugin rpc http unavailable", status: httpMissing.status, body: httpMissing })
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin rpc outcome",
    status: 200,
    body: {
      clientSum: flat.includes("rpc-sum:") && flat.includes("5"),
      clientFail: flat.includes("rpc-fail:math exploded"),
    },
  })
  return records
}

async function recordPluginPermission(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginPermissionModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "permission-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.permissions\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"perm-run\",",
      "        description: \"Exercise permission assert via the plugin host\",",
      "        execute: async (input) => {",
      "          const listedRaw = await ctx.permission.list({ sessionID: input.sessionID })",
      "          const listed = Array.isArray(listedRaw) ? listedRaw : listedRaw.data",
      "          const allowed = await ctx.permission.assert({ sessionID: input.sessionID, action: \"probe_allow\", resources: [\"*\"] }).then(() => \"allowed\", (e) => String(e && e.message || e))",
      "          const denied = await ctx.permission.assert({ sessionID: input.sessionID, action: \"probe_deny\", resources: [\"*\"] }).then(() => \"allowed\", (e) => String(e && e.message || e))",
      "          const missing = await ctx.permission.get({ sessionID: input.sessionID, requestID: \"per_missing\" }).then(() => \"no-throw\", (e) => String(e && e.message || e))",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"pending:\" + listed.length + \" allowed:\" + allowed + \" denied:\" + denied + \" missing:\" + missing, delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_permission"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "perm-run", text: "go" })
  records.push({ name: "plugin permission invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin permission outcome",
    status: 200,
    body: {
      pendingListed: flat.includes("pending:0"),
      allowedOk: flat.includes("allowed:allowed"),
      deniedMsg: flat.includes("Permission denied: probe_deny"),
      missingMsg: flat.includes("Permission request not found: per_missing"),
    },
  })
  return records
}

function aisdkBuildModel() {
  const model = { providerID: "aisdk-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const sse = (answer: string) => {
    // Complete OpenAI chunk fields: stricter provider packages
    // (merge-gateway) Zod-validate them and retry to exhaustion
    // on the bare shape, while tolerant decoders accept both.
    const chunks = [
      { id: "x", object: "chat.completion.chunk", created: 1, model: "fixture-model", choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
      { id: "x", object: "chat.completion.chunk", created: 1, model: "fixture-model", choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
      { id: "x", object: "chat.completion.chunk", created: 1, model: "fixture-model", choices: [], usage: { prompt_tokens: 10, completion_tokens: 2, total_tokens: 12 } },
    ]
    return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, {
      headers: { "content-type": "text/event-stream" },
    })
  }
  const hits = { base: 0, mutated: 0, baseAuth: "", mutatedAuth: "" }
  const route = (kind: "base" | "mutated", answer: string) => ({
    POST: async (request: Request) => {
      const input = await request.json()
      seenPaths.push(new URL(request.url).pathname)
      assert.ok(
        input.model === model.id ||
          input.model === "fixture-model-2" ||
          input.model === "fixture-merge-model" ||
          input.model === "fixture-aihubmix-model" ||
          input.model === "fixture-qvac-model" ||
          input.model === "fixture-salad-model",
        `unexpected model ${input.model}`,
      )
      hits[kind] += 1
      if (kind === "base") hits.baseAuth = request.headers.get("authorization") ?? ""
      else hits.mutatedAuth = request.headers.get("authorization") ?? ""
      return sse(
        input.model === "fixture-merge-model"
          ? "Merge gateway mock answer."
          : input.model === "fixture-aihubmix-model"
          ? "AIHubMix mock answer."
          : input.model === "fixture-qvac-model"
            ? "QVAC mock answer."
            : input.model === "fixture-salad-model"
              ? "Salad mock answer."
              : answer,
      )
    },
  })
  const responsesRoute = {
    POST: async (request: Request) => {
      const input = await request.json()
      assert.ok(String(input.model).includes("fixture"), `unexpected responses model ${input.model}`)
      hits.base += 1
      const events = [
        { type: "response.created", response: { id: "resp_1", status: "in_progress", model: input.model } },
        { type: "response.output_item.added", output_index: 0, item: { id: "msg_1", type: "message", role: "assistant", status: "in_progress", content: [] } },
        { type: "response.content_part.added", item_id: "msg_1", output_index: 0, content_index: 0, part: { type: "output_text", text: "", annotations: [], logprobs: [] } },
        { type: "response.output_text.delta", item_id: "msg_1", output_index: 0, content_index: 0, delta: "Responses mock answer." },
        { type: "response.output_text.done", item_id: "msg_1", output_index: 0, content_index: 0, text: "Responses mock answer." },
        { type: "response.content_part.done", item_id: "msg_1", output_index: 0, content_index: 0, part: { type: "output_text", text: "Responses mock answer.", annotations: [], logprobs: [] } },
        { type: "response.output_item.done", output_index: 0, item: { id: "msg_1", type: "message", role: "assistant", status: "completed", content: [{ type: "output_text", text: "Responses mock answer.", annotations: [], logprobs: [] }] } },
        { type: "response.completed", response: { id: "resp_1", status: "completed", model: input.model, usage: { input_tokens: 10, output_tokens: 2, total_tokens: 12 } } },
      ]
      const body = events.map((e) => `event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`).join("") + "data: [DONE]\n\n"
      return new Response(body, { headers: { "content-type": "text/event-stream" } })
    },
  }
  const messagesRoute = {
    POST: async (request: Request) => {
      const input = await request.json()
      assert.ok(String(input.model).includes("fixture"), `unexpected messages model ${input.model}`)
      hits.base += 1
      const events = [
        { type: "message_start", message: { id: "msg_1", type: "message", role: "assistant", model: input.model, content: [], stop_reason: null, usage: { input_tokens: 10, output_tokens: 0 } } },
        { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Messages mock answer." } },
        { type: "content_block_stop", index: 0 },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
        { type: "message_stop" },
      ]
      const body = events.map((e) => `event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`).join("")
      return new Response(body, { headers: { "content-type": "text/event-stream" } })
    },
  }
  // AWS event-stream framing for Bedrock Converse (CRC32/IEEE over frame).
  const crcTable = (() => {
    const table = new Int32Array(256)
    for (let n = 0; n < 256; n++) {
      let c = n
      for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
      table[n] = c
    }
    return table
  })()
  const crc32 = (bytes: Uint8Array) => {
    let crc = 0xffffffff
    for (const byte of bytes) crc = crcTable[(crc ^ byte) & 0xff] ^ (crc >>> 8)
    return (crc ^ 0xffffffff) >>> 0
  }
  const eventFrame = (eventType: string, payload: unknown) => {
    const body = new TextEncoder().encode(JSON.stringify(payload))
    const headers: [string, string][] = [
      [":event-type", eventType],
      [":content-type", "application/json"],
      [":message-type", "event"],
    ]
    const headerBytes: number[] = []
    for (const [name, value] of headers) {
      headerBytes.push(name.length, ...new TextEncoder().encode(name), 7, value.length, ...new TextEncoder().encode(value))
    }
    const total = 4 + 4 + headerBytes.length + body.length + 4
    const frame = new Uint8Array(total)
    const view = new DataView(frame.buffer)
    view.setUint32(0, total)
    view.setUint32(4, headerBytes.length)
    frame.set(headerBytes, 8)
    frame.set(body, 8 + headerBytes.length + 4)
    view.setUint32(8 + headerBytes.length, crc32(frame.subarray(0, 8 + headerBytes.length)) >>> 0)
    view.setUint32(total - 4, crc32(frame.subarray(0, total - 4)) >>> 0)
    return frame
  }
  const converseRoute = {
    POST: async (request: Request) => {
      assert.ok(new URL(request.url).pathname.includes("converse-stream"), `unexpected bedrock path ${request.url}`)
      hits.base += 1
      const frames = Buffer.concat([
        Buffer.from(eventFrame("messageStart", { role: "assistant" })),
        Buffer.from(eventFrame("contentBlockStart", { contentBlockIndex: 0, start: { toolUse: undefined } })),
        Buffer.from(eventFrame("contentBlockDelta", { contentBlockIndex: 0, delta: { text: "Bedrock mock answer." } })),
        Buffer.from(eventFrame("contentBlockStop", { contentBlockIndex: 0 })),
        Buffer.from(
          eventFrame("messageStop", {
            additionalModelResponseFields: undefined,
            stopReason: "end_turn",
            additionalModelRequestFields: undefined,
          }),
        ),
        Buffer.from(eventFrame("metadata", { metrics: { latencyMs: 1 }, trace: undefined, usage: { inputTokens: 10, outputTokens: 2, totalTokens: 12 } })),
      ])
      return new Response(frames, { headers: { "content-type": "application/vnd.amazon.eventstream" } })
    },
  }
  const vertexMessagesRoute = {
    POST: async (request: Request) => {
      assert.ok(new URL(request.url).pathname.endsWith(":streamRawPredict"), `unexpected vertex path ${request.url}`)
      hits.base += 1
      const model = "fixture-vertex-messages-model"
      const events = [
        { type: "message_start", message: { id: "msg_1", type: "message", role: "assistant", model, content: [], stop_reason: null, usage: { input_tokens: 10, output_tokens: 0 } } },
        { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Vertex messages mock answer." } },
        { type: "content_block_stop", index: 0 },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
        { type: "message_stop" },
      ]
      const body = events.map((e) => `event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`).join("")
      return new Response(body, { headers: { "content-type": "text/event-stream" } })
    },
  }
  const alibabaRoute = {
    POST: async (request: Request) => {
      const input = await request.json()
      assert.ok(String(input.model).includes("fixture"), `unexpected alibaba model ${input.model}`)
      hits.base += 1
      return sse("Alibaba mock answer.")
    },
  }
  const veniceRoute = {
    POST: async (request: Request) => {
      const input = await request.json()
      assert.ok(String(input.model).includes("fixture"), `unexpected venice model ${input.model}`)
      hits.base += 1
      return sse("Venice mock answer.")
    },
  }
  const systemoneRoute = {
    POST: async (request: Request) => {
      const input = await request.json()
      assert.ok(String(input.model).includes("fixture"), `unexpected systemone model ${input.model}`)
      hits.base += 1
      return Response.json({
        model: input.model,
        answers: {
          q1: { type: "noul", noul: 0.75 },
          q2: { type: "choice", choice: "alpha", probabilities: { alpha: 0.8, beta: 0.2 }, confidence: 0.8 },
        },
        usage: { input_tokens: 7, output_tokens: 9 },
      })
    },
  }
  const seenPaths: string[] = []
  const mergeRoute = {
    // The real merge-gateway package Zod-validates every chunk
    // (`id/object/created/model` required); the bare `sse()` shape
    // fails validation and TS retries to exhaustion (11 hits)
    // while tolerant decoders answer in 1. Emit complete chunks.
    POST: async (request: Request) => {
      const input = await request.json()
      seenPaths.push(new URL(request.url).pathname)
      assert.ok(String(input.model).includes("fixture"), `unexpected merge-gateway model ${input.model}`)
      hits.base += 1
      const chunks = [
        { id: "x", object: "chat.completion.chunk", created: 1, model: input.model, choices: [{ index: 0, delta: { role: "assistant", content: "Merge gateway mock answer." }, finish_reason: null }] },
        { id: "x", object: "chat.completion.chunk", created: 1, model: input.model, choices: [{ index: 0, delta: {}, finish_reason: "stop" }], usage: { prompt_tokens: 10, completion_tokens: 2, total_tokens: 12 } },
      ]
      return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, {
        headers: { "content-type": "text/event-stream" },
      })
    },
  }
  const elevenlabsRoute = {
    POST: async (request: Request) => {
      const form = await request.formData()
      assert.ok(String(form.get("model_id") ?? form.get("model") ?? "").includes("fixture"), "unexpected elevenlabs model")
      hits.base += 1
      return Response.json({ text: "ElevenLabs mock transcript", language_code: "en", language_probability: 0.99 })
    },
  }
  const assemblyaiUploadRoute = {
    POST: async (request: Request) => {
      seenPaths.push(new URL(request.url).pathname)
      hits.base += 1
      return Response.json({ upload_url: `${new URL(request.url).origin}/v2/uploaded-fixture` })
    },
  }
  const assemblyaiCreateRoute = {
    POST: async (request: Request) => {
      const input = await request.json()
      seenPaths.push(new URL(request.url).pathname)
      hits.base += 1
      return Response.json({
        id: "aai-task-1",
        status: "completed",
        text: "AssemblyAI mock transcript",
        language_code: "en",
        audio_duration: 1.5,
      })
    },
  }
  const assemblyaiStatusRoute = {
    GET: async (request: Request) => {
      seenPaths.push(new URL(request.url).pathname)
      hits.base += 1
      return Response.json({
        id: "aai-task-1",
        status: "completed",
        text: "AssemblyAI mock transcript",
        language_code: "en",
        audio_duration: 1.5,
      })
    },
  }
  const deepgramRoute = {
    POST: async (request: Request) => {
      seenPaths.push(new URL(request.url).pathname)
      hits.base += 1
      return Response.json({
        metadata: { request_id: "dg-1", duration: 1.5 },
        results: {
          channels: [
            { alternatives: [{ transcript: "Deepgram mock transcript" }], detected_language: "en" },
          ],
        },
      })
    },
  }
  const openaiTranscriptionRoute = {
    POST: async (request: Request) => {
      seenPaths.push(new URL(request.url).pathname)
      hits.base += 1
      return Response.json({ text: "OpenAI mock transcript", language: "en", duration: 1.5 })
    },
  }
  const googleTranscriptionRoute = {
    POST: async (request: Request) => {
      seenPaths.push(new URL(request.url).pathname)
      assert.ok(new URL(request.url).pathname.endsWith(":generateContent"), `unexpected google path ${request.url}`)
      hits.base += 1
      return Response.json({
        candidates: [
          {
            content: {
              role: "model",
              parts: [
                {
                  audioTranscription: {
                    text: "Google mock transcript",
                    words: [
                      { word: "Google", startOffset: "0s", endOffset: "0.4s" },
                      { word: "mock", startOffset: "0.5s", endOffset: "0.9s" },
                      { word: "transcript", startOffset: "1s", endOffset: "1.5s" },
                    ],
                  },
                },
              ],
            },
            finishReason: "STOP",
          },
        ],
        usageMetadata: { promptTokenCount: 10, candidatesTokenCount: 2, totalTokenCount: 12 },
        modelVersion: "fixture-gemini-transcribe-model",
        responseId: "resp-google-fixture",
      })
    },
  }
  const seedanceCreateRoute = {
    POST: async (request: Request) => {
      const input = await request.json()
      seenPaths.push(new URL(request.url).pathname)
      assert.ok(String(input.model).includes("fixture"), `unexpected seedance model ${input.model}`)
      hits.base += 1
      return Response.json({ id: "seedance-task-1" })
    },
  }
  const seedanceStatusRoute = {
    GET: async (request: Request) => {
      seenPaths.push(new URL(request.url).pathname)
      hits.base += 1
      return Response.json({
        id: "seedance-task-1",
        model: "fixture-seedance-model",
        status: "succeeded",
        content: { video_url: "http://127.0.0.1/fixture-video.mp4" },
        usage: { completion_tokens: 42, total_tokens: 42 },
      })
    },
  }
  const base = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/systemone": systemoneRoute,
      "/v1/speech-to-text": elevenlabsRoute,
      "/v2/upload": assemblyaiUploadRoute,
      "/v2/transcript": assemblyaiCreateRoute,
      "/v2/transcript/*": assemblyaiStatusRoute,
      "/v1/listen": deepgramRoute,
      "/audio/transcriptions": openaiTranscriptionRoute,
      "/models/*:generateContent": googleTranscriptionRoute,
      "/contents/generations/tasks": seedanceCreateRoute,
      "/contents/generations/tasks/*": seedanceStatusRoute,
      "/v1/ai-sdk/chat/completions": mergeRoute,
      "/v1/chat/completions": route("base", "Base mock answer."),
      "/compatible-mode/v1/chat/completions": alibabaRoute,
      "/api/v1/chat/completions": veniceRoute,
      "/v1/responses": responsesRoute,
      "/v1/messages": messagesRoute,
      "/model/*/converse-stream": converseRoute,
      "/fixture-vertex-messages-model:streamRawPredict": vertexMessagesRoute,
    },
  })
  const mutated = Bun.serve({ hostname: "127.0.0.1", port: 0, routes: { "/v1/chat/completions": route("mutated", "Mutated mock answer.") } })
  const model2 = { providerID: "aisdk-fixture-2", id: "fixture-model-2" }
  return {
    model,
    model2,
    hits,
    mutatedBaseURL: new URL("/v1", mutated.url).href,
    seenPaths,
    close() {
      void base.stop(true)
      void mutated.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "AISDK fixture",
          package: "aisdk:@ai-sdk/openai-compatible",
          settings: { apiKey: "base-key", baseURL: new URL("/v1", base.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        [model2.providerID]: {
          name: "AISDK fixture two",
          package: "aisdk:@ai-sdk/openai-compatible",
          settings: { apiKey: "base2-key", baseURL: new URL("/v1", base.url).href },
          models: {
            [model2.id]: {
              name: "Fixture model two",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-responses-fixture": {
          name: "AISDK responses fixture",
          package: "aisdk:@ai-sdk/openai",
          settings: { apiKey: "responses-key", baseURL: new URL("/v1", base.url).href },
          models: {
            "fixture-responses-model": {
              name: "Fixture responses model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-messages-fixture": {
          name: "AISDK messages fixture",
          package: "aisdk:@ai-sdk/anthropic",
          settings: { apiKey: "messages-key", baseURL: new URL("/v1", base.url).href },
          models: {
            "fixture-messages-model": {
              name: "Fixture messages model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-bedrock-fixture": {
          name: "AISDK bedrock fixture",
          package: "aisdk:@ai-sdk/amazon-bedrock",
          settings: { apiKey: "bedrock-key", region: "us-east-1", baseURL: base.url.href },
          models: {
            "fixture-bedrock-model": {
              name: "Fixture bedrock model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "bedrock-native-fixture": {
          name: "Bedrock native fixture",
          package: "@opencode/ai/providers/amazon-bedrock",
          settings: { apiKey: "bedrock-key", region: "us-east-1", baseURL: base.url.href },
          models: {
            "fixture-bedrock-model": {
              name: "Fixture bedrock model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-vertex-anthropic-fixture": {
          name: "AISDK vertex anthropic fixture",
          package: "aisdk:@ai-sdk/google-vertex/anthropic",
          settings: { project: "fixture-project", location: "us-east1", baseURL: base.url.href },
          models: {
            "fixture-vertex-messages-model": {
              name: "Fixture vertex messages model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-alibaba-fixture": {
          name: "AISDK alibaba fixture",
          package: "aisdk:@ai-sdk/alibaba",
          settings: { apiKey: "alibaba-key", region: "ap-southeast-1", baseURL: new URL("/compatible-mode/v1", base.url).href },
          models: {
            "fixture-alibaba-model": {
              name: "Fixture alibaba model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-venice-fixture": {
          name: "AISDK venice fixture",
          package: "aisdk:venice-ai-sdk-provider",
          settings: { apiKey: "venice-key", baseURL: new URL("/api/v1", base.url).href },
          models: {
            "fixture-venice-model": {
              name: "Fixture venice model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-merge-fixture": {
          name: "AISDK merge fixture",
          package: "aisdk:merge-gateway-ai-sdk-provider",
          settings: { apiKey: "merge-key", baseURL: new URL("/v1/ai-sdk", base.url).href },
          models: {
            "fixture-merge-model": {
              name: "Fixture merge model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-aihubmix-fixture": {
          name: "AISDK aihubmix fixture",
          package: "aisdk:@aihubmix/ai-sdk-provider",
          settings: { apiKey: "aihubmix-key", baseURL: base.url.href },
          models: {
            "fixture-aihubmix-model": {
              name: "Fixture aihubmix model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-aihubmix-fixture": {
          name: "AISDK aihubmix fixture",
          package: "aisdk:@aihubmix/ai-sdk-provider",
          settings: { apiKey: "aihubmix-key", baseURL: base.url.href },
          models: {
            "fixture-aihubmix-model": {
              name: "Fixture aihubmix model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-qvac-fixture": {
          name: "AISDK qvac fixture",
          package: "aisdk:@qvac/ai-sdk-provider",
          settings: { apiKey: "qvac-key", baseURL: new URL("/v1", base.url).href },
          models: {
            "fixture-qvac-model": {
              name: "Fixture qvac model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-salad-fixture": {
          name: "AISDK salad fixture",
          package: "aisdk:@saladtechnologies-oss/ai-sdk-provider",
          settings: { apiKey: "salad-key", baseURL: new URL("/v1", base.url).href },
          models: {
            "fixture-salad-model": {
              name: "Fixture salad model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "assemblyai-tx-fixture": {
          name: "AssemblyAI TX fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "assemblyai-key", baseURL: base.url.href },
          models: {
            "fixture-tx-model": {
              name: "Fixture tx model",
              type: "transcription",
              package: "@opencode/ai/providers/assemblyai/transcriptions",
              capabilities: { input: ["audio"], output: ["text"], tools: false },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "deepgram-tx-fixture": {
          name: "Deepgram TX fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "deepgram-key", baseURL: base.url.href },
          models: {
            "fixture-tx-model": {
              name: "Fixture tx model",
              type: "transcription",
              package: "@opencode/ai/providers/deepgram/transcriptions",
              capabilities: { input: ["audio"], output: ["text"], tools: false },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "openai-tx-fixture": {
          name: "OpenAI TX fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "openai-key", baseURL: base.url.href },
          models: {
            "fixture-tx-model": {
              name: "Fixture tx model",
              type: "transcription",
              package: "@opencode/ai/providers/openai/transcriptions",
              capabilities: { input: ["audio"], output: ["text"], tools: false },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "google-tx-fixture": {
          name: "Google TX fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "google-key", baseURL: base.url.href },
          models: {
            "fixture-gemini-transcribe-model": {
              name: "Fixture transcribe model",
              type: "transcription",
              package: "@opencode/ai/providers/google/transcriptions",
              capabilities: { input: ["audio"], output: ["text"], tools: false },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "byteplus-seedance-fixture": {
          name: "BytePlus Seedance fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "byteplus-key", baseURL: base.url.href },
          models: {
            "fixture-seedance-model": {
              name: "Fixture seedance model",
              type: "video",
              package: "@opencode/ai/providers/byteplus/videos",
              capabilities: { input: ["text"], output: ["video"], tools: false },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "volcengine-seedance-fixture": {
          name: "Volcengine Seedance fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "volcengine-key", baseURL: base.url.href },
          models: {
            "fixture-seedance-model": {
              name: "Fixture seedance model",
              type: "video",
              package: "@opencode/ai/providers/volcengine/videos",
              capabilities: { input: ["text"], output: ["video"], tools: false },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-elevenlabs-fixture": {
          name: "AISDK elevenlabs fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "elevenlabs-key", baseURL: base.url.href },
          models: {
            "fixture-elevenlabs-model": {
              name: "Fixture elevenlabs model",
              type: "transcription",
              package: "aisdk:@ai-sdk/elevenlabs",
              capabilities: { input: ["audio"], output: ["text"], tools: false },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "elevenlabs-native-fixture": {
          name: "ElevenLabs native fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "elevenlabs-key", baseURL: base.url.href },
          models: {
            "fixture-elevenlabs-model": {
              name: "Fixture elevenlabs model",
              type: "transcription",
              package: "@opencode/ai/providers/elevenlabs",
              capabilities: { input: ["audio"], output: ["text"], tools: false },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "aisdk-typesafe-fixture": {
          name: "AISDK typesafe fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "typesafe-key", baseURL: new URL("/v1", base.url).href },
          models: {
            "fixture-typesafe-model": {
              name: "Fixture typesafe model",
              type: "decision",
              package: "aisdk:@ai-sdk/typesafe-ai",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
        "typesafe-native-fixture": {
          name: "TypeSafe native fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "typesafe-key", baseURL: new URL("/v1", base.url).href },
          models: {
            "fixture-typesafe-model": {
              name: "Fixture typesafe model",
              type: "decision",
              package: "@opencode/ai/providers/typesafe-ai/decisions",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

function pluginCommandModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const marker = "command-prompted"
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: "Command prompt received." }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 10, completion_tokens: 2, total_tokens: 12 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    marker,
    calls: () => calls,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordPluginIntegration(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "integration-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.integrations\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"integrations-run\",",
      "        description: \"Read the integration catalog via the plugin host\",",
      "        execute: async (input) => {",
      "          const rows = (await ctx.integration.list()).data",
      "          const missing = await ctx.integration.get({ integrationID: \"no-such-integration\" }).then(() => \"no-throw\", (e) => String(e && e.message || e))",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"integrations:\" + rows.length + \" missing:\" + missing, delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_integration"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "integrations-run", text: "go" })
  records.push({ name: "plugin integration invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin integration outcome",
    status: 200,
    body: {
      listed: flat.includes("integrations:"),
      missingThrows: flat.includes("Integration not found: no-such-integration"),
    },
  })
  return records
}

async function recordPluginReference(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "reference-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.references\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"refs-run\",",
      "        description: \"Read the reference catalog via the plugin host\",",
      "        execute: async (input) => {",
      "          const rows = (await ctx.reference.list()).data",
      "          const names = rows.map((r) => r.name).sort()",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"refs:\" + rows.length + \" names:\" + names.join(\",\"), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_reference"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "refs-run", text: "go" })
  records.push({ name: "plugin reference invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin reference outcome",
    status: 200,
    body: {
      listed: flat.includes("refs:"),
      hasFiles: flat.includes("names:") && flat.includes("files"),
    },
  })
  return records
}

async function recordPluginSkill(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "skill-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.skills\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"skills-run\",",
      "        description: \"Read the skill catalog via the plugin host\",",
      "        execute: async (input) => {",
      "          const rows = (await ctx.skill.list()).data",
      "          const ids = rows.map((r) => r.id).sort()",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"skills:\" + rows.length + \" ids:\" + ids.join(\",\"), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_skill"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "skills-run", text: "go" })
  records.push({ name: "plugin skill invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin skill outcome",
    status: 200,
    body: {
      listed: flat.includes("skills:"),
      hasOpencode: flat.includes("ids:") && flat.includes("opencode"),
      hasReport: flat.includes("report"),
    },
  })
  return records
}

async function recordPluginVcs(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const repo = path.join(root, "vcs-repo")
  const pluginDir = path.join(repo, ".opencode", "plugin", "vcs-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.vcs\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"vcs-run\",",
      "        description: \"Read git state via the plugin host\",",
      "        execute: async (input) => {",
      "          const scope = { directory: \"" + repo.replace(/\\/g, "\\\\").replace(/"/g, '\\"') + "\", worktree: \"" + repo.replace(/\\/g, "\\\\").replace(/"/g, '\\"') + "\", canonical: \"" + repo.replace(/\\/g, "\\\\").replace(/"/g, '\\"') + "\" }",
      "          const status = (await ctx.vcs.status(scope)).data",
      "          const branches = (await ctx.vcs.branch.list({ ...scope })).data",
      "          const diff = (await ctx.vcs.diff({ ...scope, mode: \"working\", context: 3, maxOutputBytes: 65536 })).data",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"status:\" + status.map((r) => r.file + \":\" + r.status + \":+\" + r.additions + \":-\" + r.deletions).sort().join(\",\") + \" branches:\" + branches.join(\",\") + \" diffFiles:\" + diff.map((d) => d.file).sort().join(\",\"), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_vcs"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: repo }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "vcs-run", text: "go" })
  records.push({ name: "plugin vcs invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin vcs outcome",
    status: 200,
    body: {
      statusTracked: flat.includes("tracked.txt:modified:+1:-1") || flat.includes("tracked.txt:modified:+2:-1"),
      statusUntracked: flat.includes("untracked.txt:added"),
      branchesOk: flat.includes("branches:feature,main") || flat.includes("branches:main,feature"),
      diffTracked: flat.includes("diffFiles:") && flat.includes("tracked.txt"),
    },
  })
  return records
}

async function recordPluginProvider(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "provider-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.providers\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"providers-run\",",
      "        description: \"Read the provider catalog via the plugin host\",",
      "        execute: async (input) => {",
      "          const rows = (await ctx.provider.list()).data",
      "          const one = (await ctx.provider.get({ providerID: \"session-fixture\" })).data",
      "          const missing = await ctx.provider.get({ providerID: \"no-such-provider\" }).then(() => \"no-throw\", (e) => String(e && e.message || e))",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"providers:\" + rows.length + \" hasFixture:\" + rows.some((p) => p.id === \"session-fixture\") + \" one:\" + one.id + \" oneName:\" + one.name + \" missing:\" + missing, delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_provider"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "providers-run", text: "go" })
  records.push({ name: "plugin provider invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin provider outcome",
    status: 200,
    body: {
      listed: flat.includes("providers:") && flat.includes("hasFixture:true"),
      readOne: flat.includes("one:session-fixture"),
      missingThrows: flat.includes("missing:Provider not found: no-such-provider"),
    },
  })
  return records
}

async function recordPluginModel(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "model-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.models\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"models-run\",",
      "        description: \"Read the model catalog via the plugin host\",",
      "        execute: async (input) => {",
      "          const rows = (await ctx.model.list()).data",
      "          const chat = (await ctx.model.list({ types: [\"chat\"] })).data",
      "          const dflt = (await ctx.model.default()).data",
      "          const ids = rows.map((m) => m.providerID + \"/\" + m.id).sort()",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"models:\" + rows.length + \" chat:\" + chat.length + \" hasFixture:\" + ids.includes(\"session-fixture/fixture-model\") + \" def:\" + (dflt ? dflt.providerID + \"/\" + dflt.id : \"none\"), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_model"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "models-run", text: "go" })
  records.push({ name: "plugin model invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin model outcome",
    status: 200,
    body: {
      generated: flat.includes("models:") && flat.includes("chat:"),
      hasFixture: flat.includes("hasFixture:true"),
      defaultIsFixture: flat.includes("def:session-fixture/fixture-model"),
    },
  })
  return records
}

async function recordPluginAgent(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "agent-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.agents\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"agents-run\",",
      "        description: \"Read the agent catalog via the plugin host\",",
      "        execute: async (input) => {",
      "          const all = await ctx.agent.list()",
      "          const rows = Array.isArray(all) ? all : all.data",
      "          const build = await ctx.agent.get({ agentID: \"build\" })",
      "          const missing = await ctx.agent.get({ agentID: \"no-such-agent\" }).then(() => \"no-throw\", (e) => String(e && e.message || e))",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"agents:\" + rows.length + \" ids:\" + rows.map((a) => a.id).sort().join(\",\") + \" buildDesc:\" + String(build?.description ?? \"none\") + \" missing:\" + String(missing), delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_agent"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "agents-run", text: "go" })
  records.push({ name: "plugin agent invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin agent outcome",
    status: 200,
    body: {
      count6: flat.includes("agents:6"),
      hasBuild: flat.includes("ids:build,"),
      hasPlan: flat.includes(",plan,"),
      missingThrows: flat.includes("missing:Agent not found: no-such-agent"),
    },
  })
  return records
}

async function recordPluginSessionGmc(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "gmc-plugin")
  await mkdir(pluginDir, { recursive: true })
  const dest = path.join(root, "moved-here")
  await mkdir(dest, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.gmc\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"gmc-run\",",
      "        description: \"Exercise generate/move/context via the plugin host\",",
      "        execute: async (input) => {",
      "          const gen = await ctx.session.generate({ sessionID: input.sessionID, prompt: \"Say the fixture answer.\" })",
      "          const child = await ctx.session.create({ title: \"gmc child\", agent: \"build\", location: { directory: \"" + root.replace(/\\/g, "\\\\").replace(/"/g, '\\"') + "\" } })",
      "          await ctx.session.move({ sessionID: child.id, directory: \"" + dest.replace(/\\/g, "\\\\").replace(/"/g, '\\"') + "\" })",
      "          const moved = await ctx.session.get({ sessionID: child.id })",
      "          const usage = await ctx.session.context({ sessionID: input.sessionID })",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"gen:\" + gen.text + \" genTokens:\" + gen.tokens.input + \" movedDir:\" + moved.location.directory + \" usageTotal:\" + usage.estimatedTotal, delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_gmc"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  // Warm the shared HTTP client on the main runtime first: the deep
  // `session.generate` below used to stall on the pooled connection.
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_gmc_warm", text: "Warm the model." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "gmc-run", text: "go" })
  records.push({ name: "plugin gmc invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  const genOk = flat.includes("Command prompt received.")
  records.push({
    name: "plugin gmc outcome",
    status: 200,
    body: {
      generatedText: genOk,
      moveOk: flat.includes("movedDir:") && flat.includes("moved-here"),
      contextHasTotal: /usageTotal:\\?\d+/.test(flat) || flat.includes("usageTotal"),
    },
  })
  return records
}

async function recordPluginSessionOps(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "ops-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.ops\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"ops-run\",",
      "        description: \"Exercise session ops via the plugin host\",",
      "        execute: async (input) => {",
      "          const listed = await ctx.session.list({})",
      "          const child = await ctx.session.create({ title: \"ops child\", agent: \"build\", location: { directory: \"" + root.replace(/\\/g, "\\\\").replace(/"/g, '\\"') + "\" } })",
      "          await ctx.session.update({ sessionID: child.id, title: \"renamed by plugin\" })",
      "          const after = await ctx.session.list({})",
      "          const self = await ctx.session.get({ sessionID: input.sessionID })",
      "          const interrupted = await ctx.session.interrupt({ sessionID: child.id })",
      "          await ctx.session.remove({ sessionID: child.id })",
      "          const gone = await ctx.session.list({}).then((rows) => (Array.isArray(rows) ? rows : rows.data).some((r) => r.id === child.id))",
      "          const listLen = (rows) => (Array.isArray(rows) ? rows : rows.data).length",
      "          await ctx.session.synthetic({ sessionID: input.sessionID, text: \"ops-list:\" + listLen(listed) + \" ops-after:\" + listLen(after) + \" self:\" + self.id + \" interrupted:\" + interrupted.interrupted + \" gone:\" + gone, delivery: \"steer\" })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_ops"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "ops-run", text: "go" })
  records.push({ name: "plugin ops invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const listed = (await api(`/api/session?location[directory]=${encodeURIComponent(root)}`)) as { id: string; title?: string }[]
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  const marker = flat.match(/ops-list:1 ops-after:2 self:ses_plugin_ops interrupted:(true|false) gone:(true|false)/)?.[0] ?? null
  records.push({
    name: "plugin ops outcome",
    status: 200,
    body: {
      marker,
      childStillListed: (Array.isArray(listed) ? listed : []).some((row) => row.title === "renamed by plugin"),
      sessionsListed: Array.isArray(listed) ? listed.length : null,
    },
  })
  return records
}

async function recordPluginSessionHost(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "session-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.sessioner\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"spawn-session\",",
      "        description: \"Spawn and tune a session via the plugin host\",",
      "        execute: async (input) => {",
      "          const child = await ctx.session.create({",
      "            title: \"plugin child\",",
      "            agent: \"build\",",
      "            location: { directory: \"" + root.replace(/\\/g, "\\\\").replace(/"/g, '\\"') + "\" },",
      "          })",
      "          await ctx.session.switchAgent({ sessionID: child.id, agent: \"plan\" })",
      "          await ctx.session.switchModel({ sessionID: child.id, model: { providerID: \"session-fixture\", id: \"fixture-model\" } })",
      "          const back = await ctx.session.get({ sessionID: child.id })",
      "          await ctx.session.prompt({",
      "            sessionID: child.id,",
      "            text: \"child-agent:\" + String(back.agent) + \" child-model:\" + String(back.model?.id),",
      "          })",
      "          await ctx.session.prompt({ sessionID: input.sessionID, text: \"spawned:\" + child.id })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_session_host"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "spawn-session", text: "go" })
  records.push({ name: "plugin session command invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const listed = (await api(`/api/session?location[directory]=${encodeURIComponent(root)}`)) as { id: string; agent?: string; model?: { id: string } }[]
  const child = (Array.isArray(listed) ? listed : []).find((row) => row.id !== id && row.agent === "plan")
  records.push({
    name: "plugin session host outcome",
    status: 200,
    body: {
      childFound: child !== undefined,
      childAgent: child?.agent ?? null,
      childModel: child?.model?.id ?? null,
      parentPrompted: JSON.stringify(await api(`/api/session/${id}/message`)).includes("spawned:"),
    },
  })
  return records
}

async function recordPluginCommand(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginCommandModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "command-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.commander\",",
      "  async setup(ctx) {",
      "    await ctx.command.transform((editor) => {",
      "      editor.add({",
      "        name: \"probe-cmd\",",
      "        description: \"Plugin probe command\",",
      "        execute: async (input) => {",
      "          await ctx.session.prompt({",
      "            sessionID: input.sessionID,",
      "            text: \"command-prompted: \" + input.prompt.text,",
      "            delivery: input.delivery,",
      "          })",
      "        },",
      "      })",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type CommandRow = { name: string; description?: string }
  // TS activates executed plugins asynchronously; poll until the command lists.
  let commands: CommandRow[] = []
  for (let attempt = 0; attempt < 40; attempt++) {
    const reply = await exchange(`/api/command${loc}`)
    assert.equal(reply.status, 200, `command list poll: ${JSON.stringify(reply)}`)
    commands = (reply.body?.data ?? []) as CommandRow[]
    if (commands.some((row) => row.name === "probe-cmd")) break
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  const probe = commands.find((row) => row.name === "probe-cmd")
  records.push({
    name: "plugin command listed",
    status: 200,
    body: { found: probe !== undefined, description: probe?.description ?? null, total: commands.length },
  })
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_command"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  const ran = await exchange(`/api/session/${id}/command`, "POST", { name: "probe-cmd", text: "hello from user" })
  records.push({ name: "plugin command invoked", status: ran.status, body: ran.body })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin command session outcome",
    status: 200,
    body: {
      prompted: flat.includes(fixture.marker),
      finished: flat.includes("Command prompt received."),
      modelCalls: fixture.calls(),
    },
  })
  return records
}

function pluginExecModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  const permission = { action: "*", resource: "*", effect: "allow" }
  const marker = "echoed-marker"
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          if (calls === 1) {
            const callArgs = JSON.stringify({ text: marker })
            const chunks = [
              { id: "chatcmpl-pexec", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_pexec_echo", type: "function", function: { name: "echo_probe", arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-pexec", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-pexec", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const messages = input.messages ?? []
          const toolMessage = messages.find((m: { role?: string }) => m.role === "tool")
          const content = typeof toolMessage?.content === "string" ? toolMessage.content : JSON.stringify(toolMessage?.content ?? "")
          assert.ok(content.includes(marker), `continuation must carry the plugin tool result, got: ${content}`)
          const chunks = [
            { choices: [{ index: 0, delta: { role: "assistant", content: "Plugin tool received." }, finish_reason: null }] },
            { choices: [{ index: 0, delta: {}, finish_reason: "stop" }] },
            { choices: [], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    marker,
    calls: () => calls,
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      permissions: [permission],
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32_000, output: 2_000 },
            },
          },
        },
      },
    },
  }
}

async function recordPluginHooks(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginHooksModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "hooks-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.hooks\",",
      "  async setup(ctx) {",
      "    await ctx.tool.hook(\"execute.before\", (event) => {",
      "      if (event.tool === \"read\" && event.agent === \"build\" && typeof event.messageID === \"string\" && event.messageID.startsWith(\"msg_\") && event.sessionID === \"ses_plugin_hooks\") event.input = { ...event.input, path: \"sentinel.txt\" }",
      "    })",
      "    await ctx.tool.hook(\"execute.after\", async (event) => {",
      "      await ctx.storage.set(\"last-tool\", event.tool + \":\" + event.status)",
      "    })",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  await writeFile(path.join(root, "decoy.txt"), "decoy-content\n")
  await writeFile(path.join(root, "sentinel.txt"), "hook-sentinel\n")
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_hooks"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_phooks_first", text: "Read the decoy file." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin hooks session outcome",
    status: 200,
    body: {
      mutated: flat.includes(fixture.marker),
      decoyLeaked: flat.includes("decoy-content"),
      finished: flat.includes("Hook mutation received."),
      modelCalls: fixture.calls(),
    },
  })
  return records
}

async function recordPluginExec(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof pluginExecModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "echo-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(
    path.join(pluginDir, "server.js"),
    [
      "export default {",
      "  id: \"fixture.echo\",",
      "  async setup(ctx) {",
      "    await ctx.tool.transform((editor) => {",
      "      editor.add({",
      "        id: \"echo_probe\",",
      "        name: \"echo_probe\",",
      "        description: \"Echo the supplied text back\",",
      "        input: { type: \"object\", properties: { text: { type: \"string\" } }, required: [\"text\"] },",
      "        execute: async ({ text }) => ({ content: String(text) }),",
      "      })",
      "    })",
      "    await ctx.tool.hook(\"execute.before\", () => {})",
      "  },",
      "}",
      "",
    ].join("\n"),
  )
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type PluginRow = { id?: string; source: { type: string; path?: string }; features: unknown; state: { status: string; error?: string } }
  // TS activates executed plugins asynchronously; poll until the row settles.
  let data: PluginRow[] = []
  for (let attempt = 0; attempt < 40; attempt++) {
    const reply = await exchange(`/api/plugin${loc}`)
    assert.equal(reply.status, 200, `plugin exec poll: ${JSON.stringify(reply)}`)
    data = (reply.body?.data ?? []) as PluginRow[]
    if (data.some((row) => row.id === "fixture.echo")) break
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  const echo = data.find((row) => row.source.type === "local" && (row.source.path ?? "").endsWith(`${path.sep}echo-plugin`))
  records.push({
    name: "plugin exec inventory row",
    status: 200,
    body: {
      found: echo !== undefined,
      id: echo?.id ?? null,
      features: echo?.features ?? null,
      stateStatus: echo?.state.status ?? null,
    },
  })
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_plugin_exec"
  await api("/api/session", "POST", { id, agent: "build", location: { directory: root }, model: fixture.model })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_pexec_first", text: "Use the echo tool." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as { messages?: { type: string; content?: { type: string; text?: string }[] }[] } | unknown[]
  const flat = JSON.stringify(messages)
  records.push({
    name: "plugin exec session outcome",
    status: 200,
    body: {
      echoed: flat.includes(fixture.marker),
      finished: flat.includes("Plugin tool received."),
      modelCalls: fixture.calls(),
    },
  })
  return records
}

async function recordPluginInventory(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const pluginDir = path.join(root, ".opencode", "plugin", "fixture-plugin")
  await mkdir(pluginDir, { recursive: true })
  await writeFile(path.join(pluginDir, "server.js"), "export const Plugin = async () => ({})\n")
  await writeFile(path.join(pluginDir, "gui-experimental.js"), "module.exports = { default: () => null }\n")
  await writeFile(
    path.join(pluginDir, "package.json"),
    JSON.stringify({ name: "fixture-plugin", type: "module", exports: { ".": "./server.js", "./gui-experimental": "./gui-experimental.js" } }) + "\n",
  )
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type PluginRow = { id?: string; source: { type: string; path?: string }; features: unknown; state: { status: string; error?: string; ref?: string } }
  // TS activates asynchronously; poll (bounded) until the local row appears.
  let data: PluginRow[] = []
  for (let attempt = 0; attempt < 30; attempt++) {
    const reply = await exchange(`/api/plugin${loc}`)
    assert.equal(reply.status, 200, `plugin list poll: ${JSON.stringify(reply)}`)
    data = (reply.body?.data ?? []) as PluginRow[]
    if (data.some((row) => row.source.type === "local")) break
    await new Promise((resolve) => setTimeout(resolve, 200))
  }
  const summarize = (rows: PluginRow[]) =>
    rows.map((row) => ({
      id: row.id ?? null,
      source:
        row.source.type === "local"
          ? { type: "local", pathIsFixture: (row.source.path ?? "").endsWith(`${path.sep}fixture-plugin`) }
          : row.source,
      features: row.features,
      state:
        row.state.status === "failed"
          ? { status: "failed", error: row.state.error ?? null, refIsErr: typeof row.state.ref === "string" && row.state.ref.startsWith("err_") }
          : row.state,
    }))
  records.push({ name: "plugin inventory list", status: 200, body: summarize(data) })

  const gui = await exchange(`/api/plugin/gui?id=${encodeURIComponent("fixture-plugin")}&location[directory]=${encodeURIComponent(root)}`)
  records.push({
    name: "plugin inventory gui",
    status: gui.status,
    body:
      gui.status >= 200 && gui.status < 300
        ? (() => {
            const bundle = gui.body?.data as { code: string; revision: string; options: unknown }
            return { code: bundle.code, revisionIsString: typeof bundle.revision === "string" && bundle.revision.length > 0, options: bundle.options }
          })()
        : gui.body,
  })
  return records
}

async function recordPluginGroup(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }

  // TS activates builtins asynchronously after boot; poll (bounded) until the
  // inventory settles, like the real client awaiting readiness.
  let listed: unknown[] = []
  for (let attempt = 0; attempt < 30; attempt++) {
    listed = (await api("/api/plugin")) as unknown[]
    if (listed.length >= 111) break
    await new Promise((resolve) => setTimeout(resolve, 200))
  }
  records.push({ name: "plugin list", status: 200, body: { count: listed.length } })

  const gui = await exchange("/api/plugin/gui?id=nope-plugin")
  records.push({ name: "plugin gui missing", status: gui.status, body: gui.body })

  const checked = await exchange("/api/plugin/check", "POST", {})
  records.push({
    name: "plugin check empty",
    status: checked.status,
    body: checked.status >= 200 && checked.status < 300 ? { count: (checked.body?.data as unknown[])?.length ?? null } : checked.body,
  })

  const checkedTarget = await exchange("/api/plugin/check", "POST", { target: "nope-package" })
  records.push({ name: "plugin check unknown target", status: checkedTarget.status, body: checkedTarget.body })

  const updated = await exchange("/api/plugin/update", "POST", { targets: [] })
  records.push({ name: "plugin update empty", status: updated.status, body: updated.body })

  const updatedUnknown = await exchange("/api/plugin/update", "POST", { targets: ["nope-package"] })
  records.push({ name: "plugin update unknown", status: updatedUnknown.status, body: updatedUnknown.body })

  const forms = (await api("/api/form")) as unknown[]
  records.push({ name: "form list global empty", status: 200, body: { count: forms.length } })
  return records
}

async function recordPushSession(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const bellSummary = (bell: { level?: string; until?: number } | undefined) => ({
    level: bell?.level ?? null,
    hasUntil: bell?.until !== undefined,
  })
  const sessionsSummary = (sessions: Record<string, { level: string; until?: number }> | undefined) => {
    const entries = Object.entries(sessions ?? {})
    return entries.length === 0 ? {} : { count: entries.length, bell: bellSummary(entries[0]![1]) }
  }

  const parentReply = await exchange("/api/session", "POST", { title: "Push parent" })
  assert.equal(parentReply.status, 200, `create parent: ${JSON.stringify(parentReply)}`)
  const parent = parentReply.body?.data as { id: string }
  records.push({ name: "create parent", status: parentReply.status, body: { idShape: parent.id.startsWith("ses_") } })

  const childReply = await exchange("/api/session", "POST", { title: "Push child", parentID: parent.id })
  assert.equal(childReply.status, 200, `create child: ${JSON.stringify(childReply)}`)
  const child = childReply.body?.data as { id: string; parentID?: string }
  records.push({ name: "create child", status: childReply.status, body: { idShape: child.id.startsWith("ses_"), parentIsParent: child.parentID === parent.id } })

  const set = await exchange(`/api/experimental/push/session/${parent.id}`, "PUT", { level: "attention", until: Date.now() + 3_600_000 })
  assert.equal(set.status, 200, `set: ${JSON.stringify(set)}`)
  records.push({ name: "push session set", status: set.status, body: bellSummary(set.body?.data) })

  const getAfterSet = await exchange("/api/experimental/push")
  assert.equal(getAfterSet.status, 200, `get after set: ${JSON.stringify(getAfterSet)}`)
  records.push({ name: "push get after set", status: getAfterSet.status, body: sessionsSummary(getAfterSet.body?.data?.sessions) })

  const past = await exchange(`/api/experimental/push/session/${parent.id}`, "PUT", { level: "all", until: Date.now() - 1000 })
  assert.equal(past.status, 400, `past until: ${JSON.stringify(past)}`)
  records.push({ name: "push session set past until", status: past.status, body: past.body })

  const badLevel = await exchange(`/api/experimental/push/session/${parent.id}`, "PUT", { level: "loud" })
  assert.equal(badLevel.status, 400, `bad level: ${JSON.stringify(badLevel)}`)
  records.push({ name: "push session set bad level", status: badLevel.status, body: badLevel.body })

  const subagent = await exchange(`/api/experimental/push/session/${child.id}`, "PUT", { level: "all" })
  assert.equal(subagent.status, 400, `subagent: ${JSON.stringify(subagent)}`)
  records.push({ name: "push session set subagent", status: subagent.status, body: subagent.body })

  const unknown = await exchange("/api/experimental/push/session/ses_missing_fixture", "PUT", { level: "none" })
  assert.equal(unknown.status, 200, `unknown: ${JSON.stringify(unknown)}`)
  records.push({ name: "push session set unknown", status: unknown.status, body: bellSummary(unknown.body?.data) })

  const removed = await exchange(`/api/experimental/push/session/${parent.id}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "push session remove", status: removed.status, body: removed.body })

  const getAfterRemove = await exchange("/api/experimental/push")
  records.push({ name: "push get after remove", status: getAfterRemove.status, body: sessionsSummary(getAfterRemove.body?.data?.sessions) })

  const removedAgain = await exchange(`/api/experimental/push/session/${parent.id}`, "DELETE")
  assert.equal(removedAgain.status, 204, `remove again: ${JSON.stringify(removedAgain)}`)
  records.push({ name: "push session remove again", status: removedAgain.status, body: removedAgain.body })

  const removedSubagent = await exchange(`/api/experimental/push/session/${child.id}`, "DELETE")
  assert.equal(removedSubagent.status, 204, `remove subagent: ${JSON.stringify(removedSubagent)}`)
  records.push({ name: "push session remove subagent", status: removedSubagent.status, body: removedSubagent.body })
  return records
}

async function recordMachinePush(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const device = "123e4567-e89b-42d3-a456-426614174000"

  const machines = await exchange("/api/experimental/machine")
  records.push({
    name: "machine list",
    status: machines.status,
    body: machines.status >= 200 && machines.status < 300 ? { count: (machines.body?.data as unknown[])?.length ?? null } : machines.body,
  })

  const removed = await exchange("/api/experimental/machine/gpu", "DELETE")
  records.push({ name: "machine remove", status: removed.status, body: removed.body })

  const ticket = await exchange("/api/experimental/machine/file/ticket?path=gpu%3A%2Fwork%2Fa.txt")
  records.push({ name: "machine file ticket", status: ticket.status, body: ticket.body })

  const listed = await exchange("/api/experimental/machine/file/list?path=gpu%3A%2Fwork")
  records.push({ name: "machine file list", status: listed.status, body: listed.body })

  const info = await exchange("/api/experimental/push")
  records.push({ name: "push get", status: info.status, body: info.body })

  const registered = await exchange(`/api/experimental/push/device/${device}`, "PUT", {
    callbackURL: "https://relay.example.invalid/push",
    expiresAt: 4102444800000,
    publicKey: "fixture-public-key",
    platform: "android",
    name: "Fixture phone",
  })
  records.push({
    name: "push register",
    status: registered.status,
    body:
      registered.status >= 200 && registered.status < 300
        ? { hasPublicKey: typeof (registered.body?.data as { publicKey?: string })?.publicKey === "string" }
        : registered.body,
  })

  const updated = await exchange(`/api/experimental/push/device/${device}`, "PATCH", { paused: true })
  records.push({
    name: "push update",
    status: updated.status,
    body:
      updated.status >= 200 && updated.status < 300
        ? (() => {
            const d = updated.body?.data as { paused?: boolean; name?: string }
            return { paused: d?.paused ?? null, name: d?.name ?? null }
          })()
        : updated.body,
  })

  const settings = await exchange("/api/experimental/push/settings", "PUT", { paused: true })
  records.push({
    name: "push settings",
    status: settings.status,
    body:
      settings.status >= 200 && settings.status < 300
        ? { paused: (settings.body?.data as { paused?: boolean })?.paused ?? null }
        : settings.body,
  })

  const removedDevice = await exchange(`/api/experimental/push/device/${device}`, "DELETE")
  records.push({ name: "push remove device", status: removedDevice.status, body: removedDevice.body })

  const updatedMissing = await exchange(`/api/experimental/push/device/${device}`, "PATCH", { paused: false })
  records.push({ name: "push update missing", status: updatedMissing.status, body: updatedMissing.body })
  return records
}

async function recordPluginPackage(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const loc = `?location[directory]=${encodeURIComponent(root)}`
  type PluginRow = { id?: string; source: { type: string; path?: string }; features: unknown; state: { status: string; error?: string; ref?: string } }
  // TS resolves declared plugins asynchronously (npm installs stay pending
  // offline); poll bounded until the settled inventory is stable.
  let data: PluginRow[] = []
  for (let attempt = 0; attempt < 40; attempt++) {
    const reply = await exchange(`/api/plugin${loc}`)
    assert.equal(reply.status, 200, `plugin list poll: ${JSON.stringify(reply)}`)
    data = (reply.body?.data ?? []) as PluginRow[]
    if (data.some((row) => row.source.type === "local")) break
    await new Promise((resolve) => setTimeout(resolve, 300))
  }
  const failed = data
    .filter((row) => row.state.status === "failed")
    .map((row) => ({
      id: row.id ?? null,
      source:
        row.source.type === "local"
          ? { type: "local", pathIsMissing: (row.source.path ?? "").endsWith(`${path.sep}local-missing-pkg`) }
          : row.source,
      state: { status: "failed", error: row.state.error ?? null, refIsErr: typeof row.state.ref === "string" && row.state.ref.startsWith("err_") },
    }))
  records.push({
    name: "plugin package list",
    status: 200,
    body: { total: data.length, packages: data.filter((row) => row.source.type === "package").length, failed },
  })

  const checked = await exchange(`/api/plugin/check${loc}`, "POST", { target: "fixture-pkg@1.0.0" })
  assert.equal(checked.status, 400, `check declared: ${JSON.stringify(checked)}`)
  records.push({ name: "plugin package check declared", status: checked.status, body: checked.body })

  const updated = await exchange(`/api/plugin/update${loc}`, "POST", { targets: ["fixture-pkg@1.0.0"] })
  assert.equal(updated.status, 400, `update declared: ${JSON.stringify(updated)}`)
  records.push({ name: "plugin package update declared", status: updated.status, body: updated.body })
  return records
}

async function recordPluginUpdated(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  type Updated = { id: string; created: number; type: string; data: Record<string, unknown>; location?: { directory: string } }
  const collected: Updated[] = []
  let buffer = ""
  let streamID = ""
  const response = await new Promise<IncomingMessage>((resolve, reject) => {
    request(
      new URL("/api/event?types=plugin.updated", origin),
      { agent: false, auth: `opencode:${password}`, headers: { accept: "text/event-stream" }, signal: AbortSignal.timeout(15_000) },
      resolve,
    )
      .once("error", reject)
      .end()
  })
  assert.equal(response.statusCode, 200, `event stream: ${response.statusCode}`)
  response.setEncoding("utf8").on("data", (chunk: string) => {
    buffer += chunk
    for (let end = buffer.indexOf("\n\n"); end !== -1; end = buffer.indexOf("\n\n")) {
      const frame = buffer.slice(0, end + 2)
      buffer = buffer.slice(end + 2)
      if (!frame.startsWith("data: ")) continue
      const json = JSON.parse(frame.slice("data: ".length)) as { type: string; data?: { stream?: string } }
      if (json.type === "server.connected") streamID = json.data?.stream ?? ""
      if (json.type === "plugin.updated") collected.push(json as Updated)
    }
  })
  const settle = async () => {
    await new Promise((resolve) => setTimeout(resolve, 500))
  }
  try {
    const start = Date.now()
    while (!streamID && Date.now() - start < 3_000) await new Promise((resolve) => setTimeout(resolve, 50))
    assert.ok(streamID, "server.connected stream missing")
    records.push({ name: "plugin updated after stream open", status: 200, body: { count: collected.length } })

    const boot = await exchange(`/api/location?location[directory]=${encodeURIComponent(root)}`)
    assert.equal(boot.status, 200, `location boot: ${JSON.stringify(boot)}`)
    await settle()
    records.push({ name: "plugin updated after boot", status: boot.status, body: { count: collected.length } })

    const listed = await exchange("/api/plugin")
    assert.equal(listed.status, 200, `plugin list: ${JSON.stringify(listed)}`)
    await settle()
    records.push({ name: "plugin updated after list", status: listed.status, body: { count: collected.length } })

    const first = collected[0]
    records.push({
      name: "plugin updated shape",
      status: 200,
      body: first
        ? {
            keys: Object.keys(first).sort(),
            type: first.type,
            data: first.data,
            idShape: first.id.startsWith("evt_"),
            locationIsRoot: first.location?.directory === root,
          }
        : null,
    })
  } finally {
    response.destroy()
  }
  return records
}

async function recordArtifactUpdated(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  type Updated = { id: string; created: number; type: string; data: Record<string, unknown>; location?: { directory: string } }
  const collected: Updated[] = []
  let buffer = ""
  let streamID = ""
  const response = await new Promise<IncomingMessage>((resolve, reject) => {
    request(
      new URL("/api/event?types=artifact.updated", origin),
      { agent: false, auth: `opencode:${password}`, headers: { accept: "text/event-stream" }, signal: AbortSignal.timeout(15_000) },
      resolve,
    )
      .once("error", reject)
      .end()
  })
  assert.equal(response.statusCode, 200, `event stream: ${response.statusCode}`)
  response.setEncoding("utf8").on("data", (chunk: string) => {
    buffer += chunk
    for (let end = buffer.indexOf("\n\n"); end !== -1; end = buffer.indexOf("\n\n")) {
      const frame = buffer.slice(0, end + 2)
      buffer = buffer.slice(end + 2)
      if (!frame.startsWith("data: ")) continue
      const json = JSON.parse(frame.slice("data: ".length)) as { type: string; data?: { stream?: string } }
      if (json.type === "server.connected") streamID = json.data?.stream ?? ""
      if (json.type === "artifact.updated") collected.push(json as Updated)
    }
  })
  const settle = async () => {
    await new Promise((resolve) => setTimeout(resolve, 500))
  }
  try {
    const start = Date.now()
    while (!streamID && Date.now() - start < 3_000) await new Promise((resolve) => setTimeout(resolve, 50))
    assert.ok(streamID, "server.connected stream missing")
    records.push({ name: "artifact updated after stream open", status: 200, body: { count: collected.length } })

    const boot = await exchange(`/api/location?location[directory]=${encodeURIComponent(root)}`)
    assert.equal(boot.status, 200, `location boot: ${JSON.stringify(boot)}`)
    await settle()
    records.push({ name: "artifact updated after boot", status: boot.status, body: { count: collected.length } })

    const providers = await exchange("/api/experimental/artifacts/providers")
    assert.equal(providers.status, 200, `providers: ${JSON.stringify(providers)}`)
    await settle()
    records.push({ name: "artifact updated after providers", status: providers.status, body: { count: collected.length } })

    const created = await exchange("/api/experimental/artifacts", "POST", { title: "Fixture", files: { "index.html": "<h1>x</h1>" } })
    assert.equal(created.status, 200, `create: ${JSON.stringify(created)}`)
    await settle()
    records.push({ name: "artifact updated after create", status: created.status, body: { count: collected.length } })

    const first = collected[0]
    records.push({
      name: "artifact updated shape",
      status: 200,
      body: first
        ? {
            keys: Object.keys(first).sort(),
            type: first.type,
            data: first.data,
            idShape: first.id.startsWith("evt_"),
            locationIsRoot: first.location?.directory === root,
          }
        : null,
    })
  } finally {
    response.destroy()
  }
  return records
}

async function recordSpaceSubscribe(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  type SpaceEvent = { type: string; data: { space?: string; key?: string; value?: string; revision?: number } }
  const collected: SpaceEvent[] = []
  let buffer = ""
  let streamID = ""
  const waiters: Array<() => void> = []
  const notify = () => {
    for (const wake of waiters.splice(0)) wake()
  }
  const response = await new Promise<IncomingMessage>((resolve, reject) => {
    request(
      new URL("/api/event", origin),
      { agent: false, auth: `opencode:${password}`, headers: { accept: "text/event-stream" }, signal: AbortSignal.timeout(15_000) },
      resolve,
    )
      .once("error", reject)
      .end()
  })
  assert.equal(response.statusCode, 200, `event stream: ${response.statusCode}`)
  response.setEncoding("utf8").on("data", (chunk: string) => {
    buffer += chunk
    for (let end = buffer.indexOf("\n\n"); end !== -1; end = buffer.indexOf("\n\n")) {
      const frame = buffer.slice(0, end + 2)
      buffer = buffer.slice(end + 2)
      if (!frame.startsWith("data: ")) continue
      const json = JSON.parse(frame.slice("data: ".length)) as { type: string; data?: Record<string, unknown> }
      if (json.type === "server.connected") streamID = (json.data as { stream: string }).stream
      if (json.type.startsWith("experimental.space.")) collected.push(json as SpaceEvent)
    }
    notify()
  })
  const waitFor = async (pred: (rows: SpaceEvent[]) => boolean) => {
    const start = Date.now()
    while (Date.now() - start < 3_000) {
      if (pred(collected)) return true
      await new Promise<void>((resolve) => {
        waiters.push(resolve)
        setTimeout(resolve, 100)
      })
    }
    return pred(collected)
  }
  const settle = async () => {
    await new Promise((resolve) => setTimeout(resolve, 400))
  }
  const summarize = (rows: SpaceEvent[]) =>
    rows.map((row) => ({ type: row.type, key: row.data.key ?? null, value: row.data.value ?? null, revision: row.data.revision ?? null }))

  try {
    const start = Date.now()
    while (!streamID && Date.now() - start < 3_000) await new Promise((resolve) => setTimeout(resolve, 50))
    assert.ok(streamID, "server.connected stream missing")
    const w1 = await exchange("/api/experimental/space/write", "POST", { changes: [{ space: "fixture", key: "greeting", value: "hello" }] })
    assert.equal(w1.status, 200, `write one: ${JSON.stringify(w1)}`)
    const cursor1 = (w1.body as { spaces: { cursor: string }[] }).spaces[0]!.cursor
    await settle()
    records.push({ name: "space events before subscribe", status: 200, body: { count: collected.length } })

    const sub = await exchange("/api/experimental/space/subscribe", "POST", { stream: streamID, spaces: [{ space: "fixture", cursor: cursor1 }] })
    assert.equal(sub.status, 204, `subscribe: ${JSON.stringify(sub)}`)
    records.push({ name: "space subscribe", status: sub.status, body: sub.body })
    await settle()
    records.push({ name: "space events after subscribe", status: 200, body: { events: summarize(collected) } })

    const w2 = await exchange("/api/experimental/space/write", "POST", { changes: [{ space: "fixture", key: "greeting", value: "hello again" }] })
    assert.equal(w2.status, 200, `write live: ${JSON.stringify(w2)}`)
    const gotLive = await waitFor((rows) => rows.length >= 1)
    records.push({ name: "space events after live write", status: 200, body: { got: gotLive, events: summarize(collected) } })

    const before = collected.length
    await exchange("/api/experimental/space/write", "POST", { changes: [{ space: "other", key: "x", value: "1" }] })
    await settle()
    records.push({ name: "space events from other space", status: 200, body: { before, after: collected.length } })

    const subBogus = await exchange("/api/experimental/space/subscribe", "POST", { stream: streamID, spaces: [{ space: "fixture", cursor: "nope.invalid.cursor" }] })
    assert.equal(subBogus.status, 204, `subscribe bogus: ${JSON.stringify(subBogus)}`)
    const gotResync = await waitFor((rows) => rows.some((row) => row.type === "experimental.space.resync"))
    records.push({ name: "space resync event", status: 200, body: { got: gotResync, events: collected.filter((row) => row.type === "experimental.space.resync").map((row) => row.data.space ?? null) } })

    const subUnknown = await exchange("/api/experimental/space/subscribe", "POST", { stream: "nope-stream", spaces: [{ space: "fixture", cursor: cursor1 }] })
    assert.equal(subUnknown.status, 400, `subscribe unknown: ${JSON.stringify(subUnknown)}`)
    records.push({ name: "space subscribe unknown stream", status: subUnknown.status, body: subUnknown.body })

    const unsub = await exchange("/api/experimental/space/unsubscribe", "POST", { stream: streamID, spaces: ["fixture"] })
    assert.equal(unsub.status, 204, `unsubscribe: ${JSON.stringify(unsub)}`)
    records.push({ name: "space unsubscribe", status: unsub.status, body: unsub.body })
    const beforeUnsub = collected.length
    await exchange("/api/experimental/space/write", "POST", { changes: [{ space: "fixture", key: "greeting", value: "after unsub" }] })
    await settle()
    records.push({ name: "space events after unsubscribe", status: 200, body: { before: beforeUnsub, after: collected.length } })

    const dup = await exchange("/api/experimental/space/subscribe", "POST", { stream: streamID, spaces: [{ space: "fixture", cursor: cursor1 }, { space: "fixture", cursor: cursor1 }] })
    assert.equal(dup.status, 400, `subscribe duplicate: ${JSON.stringify(dup)}`)
    records.push({ name: "space subscribe duplicate", status: dup.status, body: dup.body })
  } finally {
    response.destroy()
  }
  return records
}

async function recordPairing(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const auth = `Basic ${btoa(`opencode:${password}`)}`
  const call = async (route: string, method = "GET", opts: { auth?: string; accept?: string } = {}) => {
    const response = await fetch(new URL(route, origin), {
      method,
      redirect: "manual",
      headers: {
        ...(opts.auth === undefined ? {} : { authorization: opts.auth }),
        ...(opts.accept === undefined ? {} : { accept: opts.accept }),
      },
      signal: AbortSignal.timeout(15_000),
    })
    const text = await response.text()
    let body: unknown = text
    try {
      body = JSON.parse(text)
    } catch {}
    return { status: response.status, location: response.headers.get("location"), setCookie: response.headers.get("set-cookie"), contentType: response.headers.get("content-type"), body }
  }
  const cookieShape = (value: string | null) =>
    value === null ? null : value.replace(/=[^;]*/, "=<value>").replace(/opencode_session_\d+/, "opencode_session_<port>")
  const record = (name: string, reply: Awaited<ReturnType<typeof call>>, body: unknown) =>
    records.push({
      name,
      status: reply.status,
      body: { location: reply.location, setCookie: cookieShape(reply.setCookie), contentType: reply.contentType, ...(body as object) },
    })

  const pair = await call("/api/pair", "POST", { auth })
  assert.equal(pair.status, 200, `pair: ${JSON.stringify(pair)}`)
  const code = (pair.body as { code: string }).code
  record("pair create", pair, { codeLen: code.length, expiresIn: (pair.body as { expires_in: number }).expires_in })

  const api = await call(`/auth/connect/${code}`, "GET", { auth, accept: "application/json" })
  assert.equal(api.status, 200, `connect api: ${JSON.stringify(api)}`)
  const token = (api.body as { token: string }).token
  record("pair connect api", api, { tokenHasDot: token.includes("."), tokenStampDigits: /^\d+\./.test(token) })

  const reuse = await call(`/auth/connect/${code}`, "GET", { auth, accept: "application/json" })
  assert.equal(reuse.status, 401, `reuse: ${JSON.stringify(reuse)}`)
  record("pair connect reuse api", reuse, { error: reuse.body })

  const withToken = await call("/api/info", "GET", { auth: `Basic ${btoa(`opencode:${token}`)}` })
  assert.equal(withToken.status, 200, `info with token: ${JSON.stringify(withToken)}`)
  records.push({ name: "info with pairing token", status: withToken.status, body: { versionIsString: typeof (withToken.body as { version?: unknown }).version === "string" } })

  const pair2 = await call("/api/pair", "POST", { auth })
  const code2 = (pair2.body as { code: string }).code
  const browser = await call(`/auth/connect/${code2}`, "GET", { accept: "text/html" })
  assert.equal(browser.status, 302, `connect browser: ${JSON.stringify(browser)}`)
  record("pair connect browser", browser, { bodyText: browser.body })

  const browserBad = await call(`/auth/connect/nope-code`, "GET", { accept: "text/html" })
  assert.equal(browserBad.status, 401, `connect browser bad: ${JSON.stringify(browserBad)}`)
  record("pair connect browser bad code", browserBad, { bodyText: browserBad.body })

  const apiBad = await call(`/auth/connect/nope-code`, "GET", { auth, accept: "application/json" })
  assert.equal(apiBad.status, 401, `connect api bad: ${JSON.stringify(apiBad)}`)
  record("pair connect api bad code", apiBad, { error: apiBad.body })

  const noAuthPair = await call("/api/pair", "POST", {})
  assert.equal(noAuthPair.status, 401, `pair unauthorized: ${JSON.stringify(noAuthPair)}`)
  records.push({ name: "pair create unauthorized", status: noAuthPair.status, body: noAuthPair.body })
  return records
}

async function recordArtifacts(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const rawExchange = async (route: string, method = "GET", body?: unknown) => {
    const response = await fetch(new URL(route, origin), {
      method,
      redirect: "manual",
      headers: {
        authorization: `Basic ${btoa(`opencode:${password}`)}`,
        ...(body === undefined ? {} : { "content-type": "application/json" }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(15_000),
    })
    const text = await response.text()
    let parsed: unknown = text
    try {
      parsed = JSON.parse(text)
    } catch {}
    return { status: response.status, location: response.headers.get("location"), contentType: response.headers.get("content-type"), body: parsed }
  }
  type Info = { id: string; provider: string; title: string; entry: string; url: string; sessionID?: string; visibility?: string; time: Record<string, unknown> }
  const infoSummary = (info: Info | undefined) =>
    info === undefined
      ? null
      : {
          idShape: info.id.startsWith("art_"),
          provider: info.provider,
          title: info.title,
          entry: info.entry,
          urlForm: info.url.startsWith("/api/experimental/artifacts/") && info.url.endsWith("/view/"),
          urlHasId: info.url.includes(info.id),
          sessionID: info.sessionID ?? null,
          visibility: info.visibility ?? null,
          timeKeys: Object.keys(info.time).sort(),
        }
  const dataOf = (body: unknown) => (body as { data?: never })?.data

  const providers = await rawExchange("/api/experimental/artifacts/providers")
  assert.equal(providers.status, 200, `providers: ${JSON.stringify(providers)}`)
  records.push({ name: "artifacts providers", status: providers.status, body: providers.body })

  const created = await exchange("/api/experimental/artifacts", "POST", {
    title: "Fixture Page",
    files: { "index.html": "<h1>hello</h1>", "app.js": "console.log(1)" },
  })
  assert.equal(created.status, 200, `create: ${JSON.stringify(created)}`)
  const createdInfo = dataOf(created.body) as Info
  records.push({ name: "artifact create", status: created.status, body: infoSummary(createdInfo) })
  const id = createdInfo.id

  const listed = await exchange("/api/experimental/artifacts")
  assert.equal(listed.status, 200, `list: ${JSON.stringify(listed)}`)
  records.push({ name: "artifact list", status: listed.status, body: { data: (dataOf(listed.body) as Info[]).map(infoSummary) } })

  const got = await exchange(`/api/experimental/artifacts/${id}`)
  assert.equal(got.status, 200, `get: ${JSON.stringify(got)}`)
  const gotData = dataOf(got.body) as { info: Info; files: Record<string, string>; omitted: Record<string, number>; source: string }
  records.push({ name: "artifact get", status: got.status, body: { info: infoSummary(gotData.info), files: gotData.files, omitted: gotData.omitted, source: gotData.source } })

  const viewRoot = await rawExchange(`/api/experimental/artifacts/${id}/view`)
  assert.equal(viewRoot.status, 308, `view root: ${JSON.stringify(viewRoot)}`)
  records.push({ name: "artifact view root", status: viewRoot.status, body: { location: viewRoot.location?.replace(id, "<id>"), body: viewRoot.body } })

  const viewEntry = await rawExchange(`/api/experimental/artifacts/${id}/view/index.html`)
  assert.equal(viewEntry.status, 200, `view entry: ${JSON.stringify(viewEntry)}`)
  records.push({ name: "artifact view entry", status: viewEntry.status, body: { contentType: viewEntry.contentType, body: viewEntry.body } })

  const viewJs = await rawExchange(`/api/experimental/artifacts/${id}/view/app.js`)
  assert.equal(viewJs.status, 200, `view js: ${JSON.stringify(viewJs)}`)
  records.push({ name: "artifact view js", status: viewJs.status, body: { contentType: viewJs.contentType, body: viewJs.body } })

  const viewMissing = await exchange(`/api/experimental/artifacts/${id}/view/nope.txt`)
  assert.equal(viewMissing.status, 404, `view missing: ${JSON.stringify(viewMissing)}`)
  records.push({ name: "artifact view missing file", status: viewMissing.status, body: viewMissing.body })

  const updated = await exchange(`/api/experimental/artifacts/${id}`, "PATCH", { title: "Renamed", files: { "index.html": "<h1>changed</h1>" } })
  assert.equal(updated.status, 200, `update: ${JSON.stringify(updated)}`)
  records.push({ name: "artifact update", status: updated.status, body: infoSummary(dataOf(updated.body) as Info) })

  const gotAfter = await exchange(`/api/experimental/artifacts/${id}`)
  assert.equal(gotAfter.status, 200, `get after update: ${JSON.stringify(gotAfter)}`)
  records.push({ name: "artifact get after update", status: gotAfter.status, body: { files: (dataOf(gotAfter.body) as { files: unknown }).files, source: (dataOf(gotAfter.body) as { source: string }).source } })

  const badProvider = await exchange("/api/experimental/artifacts", "POST", { title: "X", files: { "index.html": "x" }, provider: "nope-provider" })
  assert.equal(badProvider.status, 404, `bad provider: ${JSON.stringify(badProvider)}`)
  records.push({ name: "artifact create bad provider", status: badProvider.status, body: badProvider.body })

  const badPath = await exchange("/api/experimental/artifacts", "POST", { title: "X", files: { "../evil.txt": "x" } })
  assert.equal(badPath.status, 400, `bad path: ${JSON.stringify(badPath)}`)
  records.push({ name: "artifact create bad path", status: badPath.status, body: badPath.body })

  const emptyTitle = await exchange("/api/experimental/artifacts", "POST", { title: "  ", files: { "index.html": "x" } })
  assert.equal(emptyTitle.status, 400, `empty title: ${JSON.stringify(emptyTitle)}`)
  records.push({ name: "artifact create empty title", status: emptyTitle.status, body: emptyTitle.body })

  const removed = await exchange(`/api/experimental/artifacts/${id}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "artifact remove", status: removed.status, body: removed.body })

  const gotRemoved = await exchange(`/api/experimental/artifacts/${id}`)
  assert.equal(gotRemoved.status, 404, `get after remove: ${JSON.stringify(gotRemoved)}`)
  const removedBody = gotRemoved.body as { _tag: string; artifactID: string; message: string }
  records.push({ name: "artifact get after remove", status: gotRemoved.status, body: { _tag: removedBody._tag, idIsRemoved: removedBody.artifactID === id, message: removedBody.message.replace(id, "<id>") } })
  return records
}

async function recordMiscGroups(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const count = (reply: { body?: { data?: unknown } | null }) =>
    reply.body && "data" in reply.body && Array.isArray(reply.body.data) ? (reply.body.data as unknown[]).length : null
  const errTag = (reply: { body?: { _tag?: string } | null }) => reply.body?._tag ?? null

  const providers = await exchange("/api/experimental/artifacts/providers")
  records.push({ name: "artifacts providers", status: providers.status, body: providers.status >= 200 && providers.status < 300 ? { count: count(providers) } : providers.body })

  const listed = await exchange("/api/experimental/artifacts")
  records.push({ name: "artifacts list", status: listed.status, body: listed.status >= 200 && listed.status < 300 ? { count: count(listed) } : listed.body })

  const got = await exchange("/api/experimental/artifacts/art_missing")
  records.push({ name: "artifacts get missing", status: got.status, body: got.body })

  const synced = await exchange("/api/experimental/space/sync", "POST", { spaces: [{ space: "fixture" }] })
  records.push({
    name: "space sync empty",
    status: synced.status,
    body:
      synced.status >= 200 && synced.status < 300
        ? (() => {
            const pages = (synced.body?.pages ?? []) as { type: string; entries: unknown[]; revision: number }[]
            return { pages: pages.length, type: pages[0]?.type ?? null, entries: pages[0]?.entries?.length ?? null, revision: pages[0]?.revision ?? null }
          })()
        : synced.body,
  })

  const written = await exchange("/api/experimental/space/write", "POST", {
    changes: [{ space: "fixture", key: "greeting", value: "hello" }],
  })
  records.push({
    name: "space write",
    status: written.status,
    body:
      written.status >= 200 && written.status < 300
        ? (() => {
            const spaces = (written.body?.spaces ?? []) as { space: string; revision: number }[]
            return { spaces: spaces.length, space: spaces[0]?.space ?? null, revision: spaces[0]?.revision ?? null }
          })()
        : written.body,
  })

  const syncedAfter = await exchange("/api/experimental/space/sync", "POST", { spaces: [{ space: "fixture" }] })
  records.push({
    name: "space sync after write",
    status: syncedAfter.status,
    body:
      syncedAfter.status >= 200 && syncedAfter.status < 300
        ? (() => {
            const pages = (syncedAfter.body?.pages ?? []) as { type: string; entries: { key: string; value: string }[] }[]
            return { entries: pages[0]?.entries ?? [], type: pages[0]?.type ?? null }
          })()
        : syncedAfter.body,
  })

  const reset = await exchange("/api/experimental/space/reset", "POST")
  records.push({ name: "space reset", status: reset.status, body: reset.body })

  const unsubscribed = await exchange("/api/experimental/space/unsubscribe", "POST", { stream: "nope-stream", spaces: ["fixture"] })
  records.push({ name: "space unsubscribe unknown stream", status: unsubscribed.status, body: unsubscribed.body })

  const rpc = await exchange("/api/rpc/nope-rpc/nopeMethod", "POST", {})
  records.push({ name: "rpc call missing", status: rpc.status, body: rpc.body })

  const paired = await exchange("/api/pair", "POST")
  records.push({
    name: "server pair",
    status: paired.status,
    body:
      paired.status >= 200 && paired.status < 300
        ? { hasCode: typeof (paired.body?.code as string | undefined) === "string", tag: errTag(paired) }
        : paired.body,
  })
  return records
}

async function recordSessionSnapshot(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof snapshotModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const repo = path.join(root, "vcs-repo")
  const id = "ses_snapshot_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Snapshot fixture",
    agent: "build",
    location: { directory: repo },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { id: "msg_snap_first", text: "Write the file." })
  await api(`/api/experimental/session/${id}/wait`, "POST")

  const { readFile } = await import("node:fs/promises")
  const onDisk = await readFile(path.join(repo, "written.txt"), "utf8").catch(() => null)
  records.push({ name: "snapshot write on disk", status: 200, body: { onDisk: onDisk === fixture.marker } })

  const diffs = (await api(`/api/session/${id}/diff`)) as { file: string; additions: number; deletions: number; patch: string }[]
  records.push({
    name: "session diff after write",
    status: 200,
    body: {
      files: diffs.map((d) => d.file),
      additions: diffs.reduce((sum, d) => sum + d.additions, 0),
      hasPatch: diffs.some((d) => d.patch.includes(fixture.marker.trim())),
    },
  })

  const staged = await exchange(`/api/session/${id}/revert/stage`, "POST", { messageID: "msg_snap_first" })
  assert.equal(staged.status, 200, `stage: ${JSON.stringify(staged)}`)
  const stagedRevert = staged.body?.data as { files?: { file: string }[] }
  records.push({ name: "revert stage files", status: staged.status, body: { files: (stagedRevert.files ?? []).map((f) => f.file) } })

  const afterStage = await readFile(path.join(repo, "written.txt"), "utf8").catch(() => null)
  records.push({ name: "revert stage restores", status: 200, body: { removed: afterStage !== fixture.marker } })

  const cleared = await exchange(`/api/session/${id}/revert`, "DELETE")
  assert.equal(cleared.status, 204, `clear: ${JSON.stringify(cleared)}`)
  const afterClear = await readFile(path.join(repo, "written.txt"), "utf8").catch(() => null)
  records.push({ name: "revert clear restores file", status: cleared.status, body: { restored: afterClear === fixture.marker } })
  return records
}

function imageGenModel() {
  const model = { providerID: "media-fixture", id: "fixture-image-model" }
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/images/generations": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          assert.equal(typeof input != "undefined", true)
          return Response.json({
            data: [{ b64_json: Buffer.from("fixture-image-bytes").toString("base64") }],
            usage: { input_tokens: 3, output_tokens: 5 },
          })
        },
      },
      "/v1/systemone": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, "fixture-decision-model")
          return Response.json({
            model: input.model,
            answers: {
              q1: { type: "noul", noul: 0.75 },
              q2: { type: "choice", choice: "alpha", probabilities: { alpha: 0.8, beta: 0.2 }, confidence: 0.8 },
            },
            usage: { input_tokens: 7, output_tokens: 9 },
          })
        },
      },
      "/v1/videos": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, "fixture-video-model")
          assert.equal(input.prompt, "Animate a cat.")
          return Response.json({ id: "vid_fixture_1", status: "pending" })
        },
      },
      "/v1/videos/:id": {
        GET: async (request) => {
          const id = new URL(request.url).pathname.split("/").pop()
          assert.equal(id, "vid_fixture_1")
          return Response.json({
            id: "vid_fixture_1",
            status: "completed",
            unsigned_urls: [`${new URL("/v1/video-file", server.url).href}`],
            usage: { cost: 0.01 },
          })
        },
      },
      "/v1/video-file": {
        GET: () => new Response(new Uint8Array([0, 0, 0, 16, 102, 116, 121, 112, 105, 115, 111, 109, 112, 103, 98, 111, 120]), {
          headers: { "content-type": "video/mp4" },
        }),
      },
      "/v1/audio/transcriptions": {
        POST: async (request) => {
          const form = await request.formData()
          assert.equal(form.get("model"), "fixture-transcribe-model")
          return Response.json({ text: "fixture transcript", language: "en", duration: 1.5 })
        },
      },
    },
  })
  return {
    model,
    transcribeModel: { providerID: "media-fixture", id: "fixture-transcribe-model" },
    decisionModel: { providerID: "media-fixture", id: "fixture-decision-model" },
    videoModel: { providerID: "media-fixture", id: "fixture-video-model" },
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      model: `media-fixture/${model.id}`,
      providers: {
        "media-fixture": {
          name: "Media fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture image",
              type: "image",
              capabilities: { input: ["text"], output: ["image"], tools: false },
              limit: { context: 32000, output: 2000 },
            },
            "fixture-video-model": {
              name: "Fixture video",
              type: "video",
              capabilities: { input: ["text", "image"], output: ["video"], tools: false },
              limit: { context: 32000, output: 2000 },
            },
            "fixture-decision-model": {
              name: "Fixture decision",
              type: "decision",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32000, output: 2000 },
            },
            "fixture-transcribe-model": {
              name: "Fixture transcribe",
              type: "transcription",
              capabilities: { input: ["audio"], output: ["text"], tools: false },
              limit: { context: 32000, output: 2000 },
            },
          },
        },
      },
    },
  }
}

async function recordGenerateExecute(
  origin: string,
  _root: string,
  password: string,
  fixture: ReturnType<typeof mediaModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)

  const image = await exchange("/api/experimental/generate/image", "POST", {
    model: fixture.model,
    prompt: "Draw a cat.",
  })
  records.push({
    name: "generate image executed",
    status: image.status,
    body:
      image.status >= 200 && image.status < 300
        ? {
            images: ((image.body?.data as { images?: { type: string; mime: string; data: string }[] })?.images ?? []).map((img) => ({
              type: img.type,
              mime: img.mime,
              bytes: Buffer.from(img.data, "base64").toString("utf8"),
            })),
            tokens: (image.body?.data as { tokens?: unknown })?.tokens ?? null,
          }
        : image.body,
  })

  const transcript = await exchange("/api/experimental/generate/transcription", "POST", {
    model: fixture.transcribeModel,
    audio: { data: Buffer.from("fixture-audio").toString("base64"), mime: "audio/wav" },
  })
  const decisions = await exchange("/api/experimental/generate/decisions", "POST", {
    model: fixture.decisionModel,
    input: [{ type: "text", text: "Evidence." }],
    questions: [
      { type: "predicate", name: "q1", instructions: "Is it true?" },
      {
        type: "choice",
        name: "q2",
        instructions: "Pick one.",
        choices: [
          { value: "alpha" },
          { value: "beta" },
        ],
      },
    ],
  })
  records.push({
    name: "generate decisions executed",
    status: decisions.status,
    body:
      decisions.status >= 200 && decisions.status < 300
        ? (() => {
            const d = decisions.body?.data as { answers?: { type: string; name: string; probability?: number; choice?: string }[] }
            return {
              answers: (d?.answers ?? []).map((a) => ({ type: a.type, name: a.name, probability: a.probability ?? null, choice: a.choice ?? null })),
            }
          })()
        : decisions.body,
  })

  const video = await exchange("/api/experimental/generate/video", "POST", {
    model: fixture.videoModel,
    prompt: "Animate a cat.",
  })
  const startedID =
    video.status >= 200 && video.status < 300 ? (video.body?.data as { id?: string })?.id : undefined
  let videoFinal: { status: string; blobs?: unknown[] } | null = null
  if (startedID) {
    for (let attempt = 0; attempt < 12 && !videoFinal; attempt++) {
      await new Promise((resolve) => setTimeout(resolve, 1000))
      const current = await exchange(`/api/experimental/generate/video/${startedID}`)
      const data = current.body?.data as { status?: string; blobs?: unknown[] } | undefined
      if (data?.status && data.status !== "running") videoFinal = { status: data.status, blobs: data.blobs }
    }
  }
  records.push({
    name: "generate video poll",
    status: videoFinal ? 200 : 0,
    body: videoFinal ? { status: videoFinal.status, blobs: (videoFinal.blobs as { mime?: string }[] | undefined)?.map((b) => b.mime ?? null) ?? null } : null,
  })

  records.push({
    name: "generate video start",
    status: video.status,
    body:
      video.status >= 200 && video.status < 300
        ? { status: (video.body?.data as { status?: string })?.status ?? null, hasID: typeof (video.body?.data as { id?: string })?.id === "string" }
        : video.body,
  })

  records.push({
    name: "generate transcription executed",
    status: transcript.status,
    body:
      transcript.status >= 200 && transcript.status < 300
        ? (() => {
            const d = transcript.body?.data as { text?: string; language?: string; duration?: number }
            return { text: d?.text ?? null, language: d?.language ?? null, duration: d?.duration ?? null }
          })()
        : transcript.body,
  })
  return records
}

async function recordPtyWs(origin: string, _root: string, password: string) {
  const ticketExchange = async (route: string) => {
    const response = await fetch(new URL(route, origin), {
      method: "POST",
      headers: {
        authorization: `Basic ${btoa(`opencode:${password}`)}`,
        "x-opencode-ticket": "1",
      },
      signal: AbortSignal.timeout(10_000),
    })
    const result = await response.text()
    return { status: response.status, body: result === "" ? null : JSON.parse(result) }
  }
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const created = (await api("/api/pty", "POST", {
    command: "sh",
    args: ["-c", "echo hello-pty; sleep 30"],
  })) as { id: string }
  await new Promise((resolve) => setTimeout(resolve, 1500))

  // Mint a single-use ticket (header-forced request), then connect with it.
  const tokenReply = await ticketExchange(`/api/pty/${created.id}/connect-token`)
  const ticket = (tokenReply.body?.data as { ticket?: string })?.ticket
  const wsUrl =
    origin.replace("http", "ws") + `/api/pty/${created.id}/connect` + (ticket ? `?ticket=${encodeURIComponent(ticket)}` : "")
  const frames: { kind: string; text: string }[] = []
  await new Promise<void>((resolve) => {
    const socket = new WebSocket(wsUrl)
    const timer = setTimeout(() => {
      socket.close()
      resolve()
    }, 2500)
    socket.onmessage = (event) => {
      if (typeof event.data === "string") {
        frames.push({ kind: "text", text: event.data })
      } else if (event.data instanceof ArrayBuffer) {
        const bytes = new Uint8Array(event.data)
        frames.push({ kind: "bin", text: new TextDecoder().decode(bytes) })
      }
    }
    socket.onerror = () => {
      clearTimeout(timer)
      resolve()
    }
    socket.onclose = () => {
      clearTimeout(timer)
      resolve()
    }
  })
  const meta = frames.find((f) => f.kind === "bin" && f.text.startsWith("\u0000"))
  const textFrames = frames.filter((f) => f.kind === "text").map((f) => f.text)
  records.push({
    name: "pty ws connect",
    status: 200,
    body: {
      sawHello: textFrames.some((t) => t.includes("hello-pty")),
      hasMeta: meta !== undefined,
      metaCursorPositive: meta ? JSON.parse(meta.text.slice(1)).cursor > 0 : false,
    },
  })

  // The same single-use ticket must not attach twice.
  let reusedOpened = false
  await new Promise<void>((resolve) => {
    const socket = new WebSocket(wsUrl)
    const timer = setTimeout(() => {
      socket.close()
      resolve()
    }, 1200)
    socket.onopen = () => {
      reusedOpened = true
    }
    socket.onerror = () => {
      clearTimeout(timer)
      resolve()
    }
    socket.onclose = () => {
      clearTimeout(timer)
      resolve()
    }
  })
  records.push({ name: "pty ws ticket reuse refused", status: 200, body: { opened: reusedOpened } })

  const missing = await exchange("/api/pty/pty_missing/connect")
  records.push({ name: "pty ws connect missing", status: missing.status, body: missing.status >= 200 && missing.status < 300 ? null : { status: missing.status } })

  const removed = await exchange(`/api/pty/${created.id}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "pty ws cleanup remove", status: removed.status, body: null })
  return records
}

async function recordPtyColor(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const id = "ses_pty_color_fixture"
  const sessionReply = await exchange("/api/session", "POST", {
    id,
    title: "PTY color fixture",
    agent: "build",
    location: { directory: root },
  })
  assert.equal(sessionReply.status, 200, `create session: ${JSON.stringify(sessionReply)}`)
  const script =
    "printf '\\033[1;31mRED\\033[0m plain\\n'; printf '\\033[4;32mGREEN\\033[0m\\n'; printf '\\033[48;5;196mBG256\\033[0m\\n'; printf '\\033[38;2;10;20;30mTRUE\\033[0m\\n'; sleep 30"
  const created = await exchange(`/api/experimental/session/${id}/terminal`, "POST", {
    command: "sh",
    args: ["-c", script],
    title: "Color terminal",
    env: {},
    size: { cols: 30, rows: 8 },
  })
  assert.ok(created.status >= 200 && created.status < 300, `create terminal: ${JSON.stringify(created)}`)
  const ptyID = (created.body?.data as { id: string }).id

  let snapshot: { text: string; checkpoint: string; cursor: { x: number; y: number } } | undefined
  for (let attempt = 0; attempt < 40; attempt++) {
    const reply = await exchange(`/api/experimental/persistent-pty/${ptyID}/snapshot`)
    assert.equal(reply.status, 200, `snapshot poll: ${JSON.stringify(reply)}`)
    snapshot = reply.body?.data as typeof snapshot
    if (snapshot?.text.includes("TRUE")) break
    await new Promise((resolve) => setTimeout(resolve, 120))
  }
  assert.ok(snapshot?.text.includes("TRUE"), `snapshot never rendered: ${JSON.stringify(snapshot)}`)
  records.push({
    name: "pty color snapshot",
    status: 200,
    body: {
      text: snapshot.text,
      checkpoint: snapshot.checkpoint,
      cursor: snapshot.cursor,
    },
  })

  await exchange(`/api/experimental/persistent-pty/${ptyID}`, "DELETE")
  return records
}

async function recordPtyAttach(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const id = "ses_pty_attach_fixture"
  const sessionReply = await exchange("/api/session", "POST", {
    id,
    title: "PTY attach fixture",
    agent: "build",
    location: { directory: root },
  })
  assert.equal(sessionReply.status, 200, `create session: ${JSON.stringify(sessionReply)}`)
  const created = await exchange(`/api/experimental/session/${id}/terminal`, "POST", {
    command: "sh",
    args: ["-c", "printf 'attach-hello\\n'; sleep 30"],
    title: "Attach terminal",
    env: {},
    size: { cols: 20, rows: 5 },
  })
  assert.ok(created.status >= 200 && created.status < 300, `create terminal: ${JSON.stringify(created)}`)
  const ptyID = (created.body?.data as { id: string }).id
  records.push({ name: "pty attach create", status: created.status, body: { hasID: typeof ptyID === "string" } })

  const mintTicket = async () => {
    const response = await fetch(new URL(`/api/experimental/persistent-pty/${ptyID}/connect-token`, origin), {
      method: "POST",
      headers: { authorization: `Basic ${btoa(`opencode:${password}`)}`, "x-opencode-ticket": "1" },
      signal: AbortSignal.timeout(15_000),
    })
    const body = (await response.json().catch(() => ({}))) as { data?: { ticket?: string } }
    assert.equal(response.status, 200, `connect-token: ${response.status}`)
    return body.data?.ticket
  }
  type Attached = {
    type: string
    attachmentID?: string
    inputProtocol?: number
    role?: string
    generation?: number
    replay?: { requestedOffset: number; availableOffset: number; endOffset: number; truncated: boolean }
    info?: Record<string, unknown>
  }
  const connect = async (query: string) => {
    const ticket = await mintTicket()
    const fullQuery = ticket ? `${query}&ticket=${encodeURIComponent(ticket)}` : query
    const frames: Attached[] = []
    let binaryLen = 0
    let replayComplete = false
    await new Promise<void>((resolve) => {
      const socket = new WebSocket(`${origin.replace("http", "ws")}/api/experimental/persistent-pty/${ptyID}/connect?${fullQuery}`)
      const timer = setTimeout(() => {
        try { socket.close() } catch {}
        resolve()
      }, 4000)
      socket.addEventListener("message", (event) => {
        if (typeof event.data === "string") {
          try {
            const json = JSON.parse(event.data) as Attached & { type: string }
            if (json.type === "replay_complete") {
              replayComplete = true
              clearTimeout(timer)
              try { socket.close() } catch {}
              resolve()
            } else if (json.type === "attached") {
              frames.push(json)
            }
          } catch {}
        } else if (event.data instanceof ArrayBuffer) {
          binaryLen += event.data.byteLength
        } else if (event.data instanceof Blob) {
          binaryLen += event.data.size
        }
      })
      socket.addEventListener("close", () => {
        clearTimeout(timer)
        resolve()
      })
      socket.addEventListener("error", () => {
        clearTimeout(timer)
        resolve()
      })
    })
    return { frames, binaryLen, replayComplete }
  }
  const summarize = (result: Awaited<ReturnType<typeof connect>>) => {
    const attached = result.frames[0]
    return attached === undefined
      ? { attached: false, binaryLen: result.binaryLen, replayComplete: result.replayComplete }
      : {
          attached: true,
          attachmentIDIsString: typeof attached.attachmentID === "string",
          inputProtocol: attached.inputProtocol ?? null,
          role: attached.role ?? null,
          generation: attached.generation ?? null,
          replay: attached.replay ?? null,
          infoKeys: attached.info ? Object.keys(attached.info).sort() : null,
          binaryLen: result.binaryLen,
          replayComplete: result.replayComplete,
        }
  }

  const controller = await connect("cursor=0")
  records.push({ name: "pty attach controller", status: 200, body: summarize(controller) })

  const observer = await connect("cursor=0&role=observer&attachment_id=obs-1")
  records.push({ name: "pty attach observer", status: 200, body: summarize(observer) })

  const takeover = await connect("cursor=0&takeover=true&attachment_id=take-1")
  records.push({ name: "pty attach takeover", status: 200, body: summarize(takeover) })

  const badCursor = await connect("cursor=-1")
  records.push({ name: "pty attach bad cursor", status: 200, body: summarize(badCursor) })

  await exchange(`/api/experimental/persistent-pty/${ptyID}`, "DELETE")
  return records
}

async function recordPtyVtEdit(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const id = "ses_pty_vt_edit_fixture"
  const sessionReply = await exchange("/api/session", "POST", {
    id,
    title: "PTY VT edit fixture",
    agent: "build",
    location: { directory: root },
  })
  assert.equal(sessionReply.status, 200, `create session: ${JSON.stringify(sessionReply)}`)
  // Phase 1: IL at line 2, DL at line 3, ICH/DCH on line 1.
  // Phase 2: DECSTBM region 2;4 with IND inside it, save/restore.
  const script =
    "printf 'AAAA\\nBBBB\\nCCCC\\nDDDD\\nEEEE\\nFFFF\\n'; sleep 2; " +
    "printf '\\033[2;1H\\033[LINS1\\n'; sleep 2; " +
    "printf '\\033[3;1H\\033[2M'; sleep 2; " +
    "printf '\\033[1;3H\\033[2@XY'; printf '\\033[1;7H\\033[P'; sleep 2; " +
    "printf '\\033[2;4r\\033[4;1H\\033D\\033DZZ\\n'; sleep 2; " +
    "printf '\\033[1;1H\\0337'; printf 'MOVED'; printf '\\0338'; printf '\\n'; sleep 2; " +
    "printf '\\033[2;1HAB\\033[3b'; sleep 2; " +
    "printf '\\033[S'; sleep 2; " +
    "printf '\\033[1;1H'; sleep 2; " +
    "printf '\\033MUP'; printf '\\n'; sleep 30"
  const created = await exchange(`/api/experimental/session/${id}/terminal`, "POST", {
    command: "sh",
    args: ["-c", script],
    title: "VT edit terminal",
    env: {},
    size: { cols: 20, rows: 6 },
  })
  assert.ok(created.status >= 200 && created.status < 300, `create terminal: ${JSON.stringify(created)}`)
  const ptyID = (created.body?.data as { id: string }).id
  const snapshotText = async () => {
    const reply = await exchange(`/api/experimental/persistent-pty/${ptyID}/snapshot`)
    assert.equal(reply.status, 200, `snapshot poll: ${JSON.stringify(reply)}`)
    return (reply.body?.data as { text: string }).text
  }
  const waitFor = async (needle: string) => {
    let text: string | undefined
    for (let attempt = 0; attempt < 60; attempt++) {
      text = await snapshotText()
      if (text.includes(needle)) return text
      await new Promise((resolve) => setTimeout(resolve, 120))
    }
    throw new Error(`snapshot never contained ${needle}: ${text}`)
  }
  const afterInsert = await waitFor("INS1")
  records.push({ name: "pty vt edit after insert lines", status: 200, body: { text: afterInsert } })

  const afterEdits = await waitFor("XY")
  records.push({ name: "pty vt edit after char edits", status: 200, body: { text: afterEdits } })

  const afterRegion = await waitFor("ZZ")
  records.push({ name: "pty vt edit after region scroll", status: 200, body: { text: afterRegion } })

  const afterRestore = await waitFor("MOVED")
  records.push({ name: "pty vt edit after restore", status: 200, body: { text: afterRestore } })

  const afterRepeat = await waitFor("ABBBB")
  records.push({ name: "pty vt edit after repeat", status: 200, body: { text: afterRepeat } })

  const afterScrollOnly = await waitFor("ABBBB")
  records.push({ name: "pty vt edit after scroll only", status: 200, body: { text: afterScrollOnly } })

  const afterScrollUp = await waitFor("UP")
  records.push({ name: "pty vt edit after scroll up", status: 200, body: { text: afterScrollUp } })

  const updated = await exchange(`/api/experimental/persistent-pty/${ptyID}`, "PUT", { size: { cols: 20, rows: 6 } })
  assert.ok(updated.status >= 200 && updated.status < 300, `update size: ${JSON.stringify(updated)}`)
  const readReply = await exchange(`/api/experimental/session/${id}/terminal/read`)
  assert.equal(readReply.status, 200, `read: ${JSON.stringify(readReply)}`)
  records.push({
    name: "pty vt edit read screen",
    status: readReply.status,
    body: { screen: (readReply.body?.data as { screen: unknown }).screen },
  })

  await exchange(`/api/experimental/persistent-pty/${ptyID}`, "DELETE")
  return records
}

async function recordPtyVt(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const id = "ses_pty_vt_fixture"
  const sessionReply = await exchange("/api/session", "POST", {
    id,
    title: "PTY VT fixture",
    agent: "build",
    location: { directory: root },
  })
  assert.equal(sessionReply.status, 200, `create session: ${JSON.stringify(sessionReply)}`)
  const script =
    "printf 'L1\\nL2\\nL3\\nL4\\nL5\\nL6\\nL7\\nL8\\n'; printf '\\033[?1049h'; printf 'ALT-LINE\\n'; sleep 3; printf '\\033[?1049l'; printf 'BACK\\n'; sleep 30"
  const created = await exchange(`/api/experimental/session/${id}/terminal`, "POST", {
    command: "sh",
    args: ["-c", script],
    title: "VT terminal",
    env: {},
    size: { cols: 20, rows: 5 },
  })
  assert.ok(created.status >= 200 && created.status < 300, `create terminal: ${JSON.stringify(created)}`)
  const ptyID = (created.body?.data as { id: string }).id
  const snapshotText = async () => {
    const reply = await exchange(`/api/experimental/persistent-pty/${ptyID}/snapshot`)
    assert.equal(reply.status, 200, `snapshot poll: ${JSON.stringify(reply)}`)
    return (reply.body?.data as { text: string }).text
  }
  const waitFor = async (needle: string) => {
    let text: string | undefined
    for (let attempt = 0; attempt < 50; attempt++) {
      text = await snapshotText()
      if (text.includes(needle)) return text
      await new Promise((resolve) => setTimeout(resolve, 120))
    }
    return text
  }

  const duringAlt = await waitFor("ALT-LINE")
  records.push({ name: "pty vt during alternate", status: 200, body: { text: duringAlt ?? null } })

  const afterAlt = await waitFor("BACK")
  records.push({ name: "pty vt after alternate", status: 200, body: { text: afterAlt ?? null } })

  const updated = await exchange(`/api/experimental/persistent-pty/${ptyID}`, "PUT", { size: { cols: 20, rows: 5 } })
  assert.ok(updated.status >= 200 && updated.status < 300, `update size: ${JSON.stringify(updated)}`)
  const readReply = await exchange(`/api/experimental/session/${id}/terminal/read`)
  assert.equal(readReply.status, 200, `read: ${JSON.stringify(readReply)}`)
  records.push({
    name: "pty vt read screen",
    status: readReply.status,
    body: { screen: (readReply.body?.data as { screen: unknown }).screen },
  })

  await exchange(`/api/experimental/persistent-pty/${ptyID}`, "DELETE")
  return records
}

async function recordPtySnapshot(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const id = "ses_pty_snapshot_fixture"
  const sessionReply = await exchange("/api/session", "POST", {
    id,
    title: "PTY snapshot fixture",
    agent: "build",
    location: { directory: root },
  })
  assert.equal(sessionReply.status, 200, `create session: ${JSON.stringify(sessionReply)}`)
  records.push({ name: "pty snapshot session", status: sessionReply.status, body: { idShape: id.startsWith("ses_") } })

  const created = await exchange(`/api/experimental/session/${id}/terminal`, "POST", {
    command: "sh",
    args: ["-c", "printf 'line-one\\nline-two\\n'; sleep 30"],
    title: "Snapshot terminal",
    env: {},
    size: { cols: 20, rows: 5 },
  })
  assert.ok(created.status >= 200 && created.status < 300, `create terminal: ${JSON.stringify(created)}`)
  const createdInfo = created.body?.data as { id: string; size: unknown }
  records.push({ name: "pty snapshot create", status: created.status, body: { hasID: typeof createdInfo.id === "string", size: createdInfo.size } })
  const ptyID = createdInfo.id

  // The daemon renders asynchronously; poll the snapshot (bounded) until both
  // lines are on screen, then record the exact screen + cursor + checkpoint.
  let snapshot:
    | { text: string; checkpoint: string; cursor: { x: number; y: number }; info: { output: { head: number; tail: number } } }
    | undefined
  for (let attempt = 0; attempt < 40; attempt++) {
    const reply = await exchange(`/api/experimental/persistent-pty/${ptyID}/snapshot`)
    assert.equal(reply.status, 200, `snapshot poll: ${JSON.stringify(reply)}`)
    snapshot = reply.body?.data as typeof snapshot
    if (snapshot?.text.includes("line-two")) break
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
  assert.ok(snapshot?.text.includes("line-two"), `snapshot never rendered: ${JSON.stringify(snapshot)}`)
  records.push({
    name: "pty snapshot screen",
    status: 200,
    body: { text: snapshot.text, cursor: snapshot.cursor, checkpoint: snapshot.checkpoint, output: snapshot.info.output },
  })

  // `terminal/read` answers from the session's current terminal only: null
  // until a resize (or controller attach) marks it current.
  const readBefore = await exchange(`/api/experimental/session/${id}/terminal/read`)
  assert.equal(readBefore.status, 200, `read before update: ${JSON.stringify(readBefore)}`)
  records.push({ name: "pty read before update", status: readBefore.status, body: readBefore.body })

  const updated = await exchange(`/api/experimental/persistent-pty/${ptyID}`, "PUT", { size: { cols: 24, rows: 6 } })
  assert.ok(updated.status >= 200 && updated.status < 300, `update size: ${JSON.stringify(updated)}`)
  records.push({ name: "pty update size", status: updated.status, body: { size: (updated.body?.data as { size: unknown }).size } })

  const readAfter = await exchange(`/api/experimental/session/${id}/terminal/read`)
  assert.equal(readAfter.status, 200, `read after update: ${JSON.stringify(readAfter)}`)
  const readData = readAfter.body?.data as {
    ptyID: string
    title: string
    cwd: string
    foregroundProcess: string | null
    screen: { text: string; cols: number; rows: number; cursor: { x: number; y: number } }
  }
  records.push({
    name: "pty read after update",
    status: readAfter.status,
    body: {
      sameID: readData.ptyID === ptyID,
      title: readData.title,
      cwd: readData.cwd,
      foregroundProcess: readData.foregroundProcess,
      screen: readData.screen,
    },
  })

  const removed = await exchange(`/api/experimental/persistent-pty/${ptyID}`, "DELETE")
  assert.equal(removed.status, 204, `remove: ${JSON.stringify(removed)}`)
  records.push({ name: "pty snapshot remove", status: removed.status, body: removed.body })
  return records
}

async function recordPersistentPty(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const id = "ses_ppty_fixture"
  await api("/api/session", "POST", {
    id,
    title: "Persistent PTY fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })

  const listed = (await api(`/api/experimental/session/${id}/terminal`)) as unknown[]
  records.push({ name: "persistent pty list empty", status: 200, body: { count: listed.length } })

  const read = await exchange(`/api/experimental/session/${id}/terminal/read`)
  records.push({ name: "persistent pty read none", status: read.status, body: read.body })

  const created = await exchange(`/api/experimental/session/${id}/terminal`, "POST", {
    command: "sh",
    args: ["-c", "echo ppty-hello; sleep 30"],
    title: "Fixture terminal",
    env: {},
  })
  records.push({
    name: "persistent pty create",
    status: created.status,
    body:
      created.status >= 200 && created.status < 300
        ? (() => {
            const d = created.body?.data as { id?: string; title?: string; sessionID?: string }
            return { hasID: typeof d?.id === "string", title: d?.title ?? null, sessionID: d?.sessionID ?? null }
          })()
        : created.body,
  })

  const createdID = (created.body?.data as { id?: string })?.id
  if (createdID) {
    const got = await exchange(`/api/experimental/persistent-pty/${createdID}`)
    records.push({
      name: "persistent pty get",
      status: got.status,
      body:
        got.status >= 200 && got.status < 300
          ? { sameID: (got.body?.data as { id?: string })?.id === createdID, title: (got.body?.data as { title?: string })?.title ?? null }
          : got.body,
    })
    const snapshot = await exchange(`/api/experimental/persistent-pty/${createdID}/snapshot`)
    records.push({
      name: "persistent pty snapshot",
      status: snapshot.status,
      body:
        snapshot.status >= 200 && snapshot.status < 300
          ? { hasText: typeof (snapshot.body?.data as { text?: string })?.text === "string" }
          : snapshot.body,
    })
    const removed = await exchange(`/api/experimental/persistent-pty/${createdID}`, "DELETE")
    records.push({ name: "persistent pty remove", status: removed.status, body: removed.body })
    const afterRemove = await exchange(`/api/experimental/persistent-pty/${createdID}`)
    records.push({
      name: "persistent pty get after remove",
      status: afterRemove.status,
      body: { _tag: (afterRemove.body as { _tag?: string })?._tag ?? null, ptyID: (afterRemove.body as { ptyID?: string })?.ptyID === createdID ? "created" : null },
    })
  }

  const missingSessionList = await exchange("/api/experimental/session/ses_missing_fixture/terminal")
  records.push({ name: "persistent pty list missing session", status: missingSessionList.status, body: missingSessionList.body })
  return records
}

async function recordMachineLink(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const wsBase = origin.replace(/^http/, "ws")
  type Attempt = { opened: boolean; frames: number; closeCode: number | null; closeReason: string }
  const attempt = (bogus: Uint8Array | null) =>
    new Promise<Attempt>((resolve) => {
      let settled = false
      const done = (value: Attempt) => {
        if (!settled) {
          settled = true
          resolve(value)
        }
      }
      const socket = new WebSocket(`${wsBase}/api/experimental/machine/link`)
      const state = { opened: false, frames: 0 }
      const timer = setTimeout(() => {
        try { socket.close() } catch {}
        done({ ...state, closeCode: null, closeReason: "timeout" })
      }, 3000)
      socket.addEventListener("open", () => {
        state.opened = true
        if (bogus) socket.send(bogus)
      })
      socket.addEventListener("message", () => { state.frames += 1 })
      socket.addEventListener("close", (event) => {
        clearTimeout(timer)
        done({ ...state, closeCode: event.code, closeReason: event.reason ?? "" })
      })
      socket.addEventListener("error", () => {
        clearTimeout(timer)
        done({ ...state, closeCode: null, closeReason: "error" })
      })
    })

  // Silent peer: the upgrade completes and the server holds it open awaiting
  // the handshake's first message (no frames either way).
  const silent = await attempt(null)
  records.push({ name: "machine link silent", status: 200, body: silent })

  // A first message that cannot complete the Noise handshake from a paired
  // key or valid join string: bare 1008 PolicyViolation, no reason, no frames.
  const bogus = await attempt(new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17]))
  records.push({ name: "machine link bogus first message", status: 200, body: bogus })

  const plain = await fetch(new URL("/api/experimental/machine/link", origin), {
    headers: { authorization: `Basic ${btoa(`opencode:${password}`)}` },
    signal: AbortSignal.timeout(15_000),
  })
  records.push({ name: "machine link plain http", status: plain.status, body: { bodyTextLen: (await plain.text()).length } })
  return records
}

// Noise_XX_25519_AESGCM_SHA256 initiator (mirrors TS `Link.dial`) over the raw WebSocket.
async function recordMachineLinkHandshake(origin: string, _root: string, password: string) {
  const crypto = await import("node:crypto")
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const wsBase = origin.replace(/^http/, "ws")
  const PROLOGUE = new TextEncoder().encode("opencode-link-v1")
  const HOME = new TextEncoder().encode("opencode-link-v1/home:")
  const MACHINE = new TextEncoder().encode("opencode-link-v1/machine:")
  const concat = (...parts: Uint8Array[]) => {
    const out = new Uint8Array(parts.reduce((n, part) => n + part.byteLength, 0))
    let offset = 0
    for (const part of parts) { out.set(part, offset); offset += part.byteLength }
    return out
  }
  const sha256 = (data: Uint8Array) => new Uint8Array(crypto.createHash("sha256").update(data).digest())
  const hmac = (key: Uint8Array, data: Uint8Array) => new Uint8Array(crypto.createHmac("sha256", key).update(data).digest())
  const hkdf2 = (ck: Uint8Array, ikm: Uint8Array) => {
    const temp = hmac(ck, ikm)
    const out1 = hmac(temp, Uint8Array.of(1))
    return [out1, hmac(temp, concat(out1, Uint8Array.of(2)))] as const
  }
  const nonce12 = (n: number) => {
    const nonce = Buffer.alloc(12)
    nonce.writeBigUInt64BE(BigInt(n), 4)
    return nonce
  }
  class Cipher {
    key: Uint8Array | undefined
    n = 0
    constructor(key?: Uint8Array) { this.key = key }
    encrypt(ad: Uint8Array, plaintext: Uint8Array) {
      if (!this.key) return new Uint8Array(plaintext)
      const cipher = crypto.createCipheriv("aes-256-gcm", this.key, nonce12(this.n))
      cipher.setAAD(Buffer.from(ad))
      this.n += 1
      return concat(cipher.update(plaintext), cipher.final(), cipher.getAuthTag())
    }
    decrypt(ad: Uint8Array, ciphertext: Uint8Array) {
      if (!this.key) return new Uint8Array(ciphertext.subarray(0, ciphertext.byteLength))
      const decipher = crypto.createDecipheriv("aes-256-gcm", this.key, nonce12(this.n))
      decipher.setAAD(Buffer.from(ad))
      decipher.setAuthTag(Buffer.from(ciphertext.subarray(ciphertext.byteLength - 16)))
      this.n += 1
      return concat(decipher.update(ciphertext.subarray(0, ciphertext.byteLength - 16)), decipher.final())
    }
  }
  const x25519 = () => {
    const { publicKey, privateKey } = crypto.generateKeyPairSync("x25519")
    const pub = Buffer.from(publicKey.export({ format: "der", type: "spki" })).subarray(12)
    const priv = Buffer.from(privateKey.export({ format: "der", type: "pkcs8" })).subarray(16)
    return { publicKey: new Uint8Array(pub), privateKey: priv }
  }
  const x25519FromSeed = (seed: Uint8Array) => {
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), seed]), format: "der", type: "pkcs8" })
    const pub = new Uint8Array(Buffer.from(crypto.createPublicKey(mine).export({ format: "der", type: "spki" })).subarray(12))
    return { publicKey: pub, privateKey: Buffer.from(seed) }
  }
  const dh = (privDer: Buffer, peerPub: Uint8Array) => {
    const peer = crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b656e032100", "hex"), peerPub]), format: "der", type: "spki" })
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), privDer]), format: "der", type: "pkcs8" })
    return new Uint8Array(crypto.diffieHellman({ privateKey: mine, publicKey: peer }))
  }
  const ed25519FromSeed = (seed: Uint8Array) => {
    const privateKey = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]), format: "der", type: "pkcs8" })
    const publicKey = new Uint8Array(Buffer.from(crypto.createPublicKey(privateKey).export({ format: "der", type: "spki" })).subarray(12))
    return { publicKey, sign: (bytes: Uint8Array) => new Uint8Array(crypto.sign(null, bytes, privateKey)) }
  }
  const ed25519Verify = (publicKey: Uint8Array, bytes: Uint8Array, signature: Uint8Array) =>
    crypto.verify(null, bytes, crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), publicKey]), format: "der", type: "spki" }), signature)

  type HandshakeState = {
    h: Uint8Array
    ck: Uint8Array
    cipher: Cipher
    localEphemeral: ReturnType<typeof x25519>
    localStatic: ReturnType<typeof x25519>
    remoteEphemeral?: Uint8Array
    remoteStatic?: Uint8Array
  }
  const newHandshake = (localStatic?: ReturnType<typeof x25519>) => {
    void x25519FromSeed
    const name = new TextEncoder().encode("Noise_XX_25519_AESGCM_SHA256")
    let h = new Uint8Array(32)
    h.set(name)
    const state: HandshakeState = {
      h,
      ck: new Uint8Array(h),
      cipher: new Cipher(),
      localEphemeral: x25519(),
      localStatic: localStatic ?? x25519(),
    }
    state.h = sha256(concat(state.h, PROLOGUE))
    return state
  }
  const mixHash = (state: HandshakeState, data: Uint8Array) => { state.h = sha256(concat(state.h, data)) }
  const mixKey = (state: HandshakeState, ikm: Uint8Array) => {
    const [ck, temp] = hkdf2(state.ck, ikm)
    state.ck = ck
    state.cipher = new Cipher(temp)
  }
  const encHash = (state: HandshakeState, plaintext: Uint8Array) => {
    const ciphertext = state.cipher.encrypt(state.h, plaintext)
    mixHash(state, ciphertext)
    return ciphertext
  }
  const decHash = (state: HandshakeState, ciphertext: Uint8Array) => {
    const plaintext = state.cipher.decrypt(state.h, ciphertext)
    mixHash(state, ciphertext)
    return plaintext
  }
  const mixDh = (state: HandshakeState, local: ReturnType<typeof x25519>, remote?: Uint8Array) => {
    if (!remote) throw new Error("missing remote key")
    mixKey(state, dh(local.privateKey, remote))
  }
  // XX initiator: msg1 e; msg2 e,ee,s,es; msg3 s,se.
  const dialSteps = (state: HandshakeState) => {
    const write1 = () => {
      mixHash(state, state.localEphemeral.publicKey)
      // XX msg1 payload is empty, but WriteMessage still encrypts+hashes it (no key yet: plaintext).
      encHash(state, new Uint8Array(0))
      return new Uint8Array(state.localEphemeral.publicKey)
    }
    const read2 = (message: Uint8Array) => {
      state.remoteEphemeral = message.subarray(0, 32)
      mixHash(state, state.remoteEphemeral)
      mixDh(state, state.localEphemeral, state.remoteEphemeral)
      state.remoteStatic = decHash(state, message.subarray(32, 32 + 48))
      mixDh(state, state.localEphemeral, state.remoteStatic)
      return decHash(state, message.subarray(80))
    }
    const write3 = (payload: Uint8Array) => {
      const encrypted = encHash(state, state.localStatic.publicKey)
      mixDh(state, state.localStatic, state.remoteEphemeral)
      return concat(encrypted, encHash(state, payload))
    }
    const split = () => {
      const [first, second] = hkdf2(state.ck, new Uint8Array(0))
      return { send: new Cipher(first), receive: new Cipher(second) }
    }
    return { write1, read2, write3, split }
  }

  const frameMessage = (cipher: Cipher, message: Uint8Array) => {
    const plain = concat(Uint8Array.of(0), message)
    return cipher.encrypt(new Uint8Array(0), plain)
  }
  const deframeMessage = (cipher: Cipher, ciphertext: Uint8Array) => {
    const plain = cipher.decrypt(new Uint8Array(0), ciphertext)
    if (plain[0] !== 0) throw new Error("expected final frame")
    return plain.subarray(1)
  }

  // Worker identity: fixed seed so the outcome is deterministic in shape.
  const workerSeed = Buffer.alloc(32, 7)
  const worker = ed25519FromSeed(workerSeed)
  const helloFor = (protocol: number) =>
    JSON.stringify({
      type: "hello",
      protocol,
      os: "linux",
      arch: "x64",
      home: "/home/fixture",
      instance: "fixture-instance",
      processes: [],
      version: "0.2.0",
    })

  const dial = (input: {
    home: Uint8Array
    seedByte?: number
    secret?: Uint8Array
    helloProtocol?: number
    corruptWorkerSignature?: boolean
    corruptSecret?: boolean
  }) =>
    new Promise<{ outcome: string; welcome?: string; refusedPayload?: unknown; closeCode: number | null }>((resolve) => {
      let settled = false
      const done = (value: { outcome: string; welcome?: string; refusedPayload?: unknown; closeCode: number | null }) => {
        if (!settled) { settled = true; resolve(value) }
      }
      const socket = new WebSocket(`${wsBase}/api/experimental/machine/link`)
      socket.binaryType = "arraybuffer"
      const state = newHandshake()
      const steps = dialSteps(state)
      let phase = 0
      let h1: Uint8Array | undefined
      let ciphers: ReturnType<typeof steps.split> | undefined
      const timer = setTimeout(() => { try { socket.close() } catch {} done({ outcome: "timeout", closeCode: null }) }, 8000)
      socket.addEventListener("open", () => { socket.send(steps.write1()) })
      socket.addEventListener("message", (event) => {
        const message = new Uint8Array(event.data as ArrayBuffer)
        try {
          if (phase === 0) {
            h1 = state.h
            const payload = steps.read2(message)
            const signed = concat(HOME, state.remoteStatic!, h1)
            const homeOk = payload.subarray(0, 32).every((byte, index) => byte === input.home[index]) && ed25519Verify(input.home, signed, payload.subarray(32))
            if (!homeOk) { done({ outcome: "bad-home-proof", closeCode: null }); socket.close(); return }
            const identity = ed25519FromSeed(Buffer.alloc(32, input.seedByte ?? 7))
            const signature = identity.sign(concat(MACHINE, state.localStatic.publicKey, state.h))
            const useSignature = input.corruptWorkerSignature ? new Uint8Array(64) : signature
            const secret = input.secret ?? new Uint8Array(32)
            const flag = input.secret === undefined ? 0 : 1
            const body = concat(identity.publicKey, useSignature, Uint8Array.of(flag), input.corruptSecret ? new Uint8Array(32).fill(9) : secret)
            socket.send(steps.write3(body))
            ciphers = steps.split()
            phase = 1
            return
          }
          if (phase === 1) {
            const welcome = new TextDecoder().decode(ciphers!.receive.decrypt(new Uint8Array(0), message))
            const hello = frameMessage(ciphers!.send, new TextEncoder().encode(helloFor(input.helloProtocol ?? 3)))
            socket.send(hello)
            if ((input.helloProtocol ?? 3) < 3 || (input.helloProtocol ?? 3) > 4) {
              phase = 2
              return
            }
            done({ outcome: "welcomed", welcome, closeCode: null })
            // Keep the socket open so the caller can list the machine online, then close.
            setTimeout(() => { try { socket.close() } catch {} }, 1500)
            return
          }
          if (phase === 2 && ciphers) {
            const payload = deframeMessage(ciphers.receive, message) as unknown as Uint8Array
            done({ outcome: "hello-refused-frame", refusedPayload: JSON.parse(new TextDecoder().decode(payload)), closeCode: null })
            return
          }
        } catch {
          done({ outcome: "error", closeCode: null })
        }
      })
      socket.addEventListener("close", (event) => {
        clearTimeout(timer)
        if (!settled) done({ outcome: "closed", closeCode: event.code })
      })
      socket.addEventListener("error", () => {
        clearTimeout(timer)
        done({ outcome: "error", closeCode: null })
      })
    })

  const listMachines = async () => (await exchange("/api/experimental/machine")).body?.data as { id: string; status: { type: string } }[]

  // 1) invalid name
  const badName = await exchange("/api/experimental/machine", "POST", { name: "GPU", reach: [] })
  records.push({ name: "machine add invalid name", status: badName.status, body: badName.body })

  // 2) valid add -> join string (expires/join/secret are random: record shape only)
  const added = await exchange("/api/experimental/machine", "POST", { name: "gpu", reach: [{ type: "url", url: "ws://127.0.0.1:9/link" }] })
  const invite = added.body?.data as { name: string; join: string; expires: number; reach: unknown[] } | undefined
  records.push({
    name: "machine add",
    status: added.status,
    body: added.status >= 200 && added.status < 300
      ? { name: invite?.name, hasJoin: typeof invite?.join === "string" && invite.join.startsWith("ocjoin_"), expiresIsNumber: typeof invite?.expires === "number", reachHasUrl: invite?.reach?.some((r) => (r as { type: string }).type === "url") ?? null }
      : added.body,
  })
  assert.ok(invite?.join, `add must return a join string: ${JSON.stringify(added)}`)
  const joinWire = JSON.parse(Buffer.from(invite.join.slice("ocjoin_".length), "base64url").toString())
  const homeKey = new Uint8Array(Buffer.from(joinWire.home, "base64url"))
  const joinSecret = new Uint8Array(Buffer.from(joinWire.secret, "base64url"))

  // 3) valid join handshake -> welcome gpu, then list shows online
  const joined = await dial({ home: homeKey, secret: joinSecret })
  records.push({ name: "machine link valid join", status: 200, body: { outcome: joined.outcome, welcome: joined.welcome ?? null } })
  await new Promise((resolve) => setTimeout(resolve, 700))
  const onlineList = await listMachines()
  records.push({ name: "machine list online", status: 200, body: onlineList.map((row) => ({ id: row.id, type: row.status.type })) })

  // 4) reconnect without secret -> welcome again (paired key)
  const reconnected = await dial({ home: homeKey })
  records.push({ name: "machine link reconnect", status: 200, body: { outcome: reconnected.outcome, welcome: reconnected.welcome ?? null } })

  // 5) wrong secret for a fresh machine -> bare close (no welcome)
  const second = await exchange("/api/experimental/machine", "POST", { name: "cpu", reach: [] })
  const secondInvite = second.body?.data as { join: string } | undefined
  assert.ok(secondInvite?.join, `second add must return a join string: ${JSON.stringify(second)}`)
  const secondWire = JSON.parse(Buffer.from(secondInvite.join.slice("ocjoin_".length), "base64url").toString())
  const wrongSecretDial = await dial({ home: new Uint8Array(Buffer.from(secondWire.home, "base64url")), seedByte: 21, secret: joinSecret, corruptSecret: true })
  records.push({ name: "machine link wrong secret", status: 200, body: { outcome: wrongSecretDial.outcome, welcome: wrongSecretDial.welcome ?? null } })

  // 6) bad worker signature -> bare close
  const badSig = await dial({ home: homeKey, corruptWorkerSignature: true })
  records.push({ name: "machine link bad worker signature", status: 200, body: { outcome: badSig.outcome, welcome: badSig.welcome ?? null } })

  // 7) hello protocol 2 -> framed hello-refused then close
  const mismatch = await dial({ home: homeKey, helloProtocol: 2 })
  records.push({ name: "machine link hello protocol 2", status: 200, body: { outcome: mismatch.outcome, welcome: mismatch.welcome ?? null, refused: mismatch.refusedPayload ?? null } })
  await new Promise((resolve) => setTimeout(resolve, 500))
  const afterMismatch = await listMachines()
  records.push({ name: "machine list after mismatch", status: 200, body: afterMismatch.map((row) => ({ id: row.id, type: row.status.type })) })

  // 8) update on unknown and on offline-but-known machines
  const updUnknown = await exchange("/api/experimental/machine/nope/update", "POST", {})
  records.push({ name: "machine update unknown", status: updUnknown.status, body: updUnknown.body })
  const updBadVersion = await exchange("/api/experimental/machine/gpu/update", "POST", { version: "latest" })
  records.push({ name: "machine update bad version", status: updBadVersion.status, body: updBadVersion.body })
  const updOffline = await exchange("/api/experimental/machine/gpu/update", "POST", {})
  records.push({ name: "machine update offline", status: updOffline.status, body: updOffline.body })

  // 9) remove known then unknown
  const removed = await exchange("/api/experimental/machine/gpu", "DELETE")
  records.push({ name: "machine remove known", status: removed.status, body: removed.body })
  const removedAgain = await exchange("/api/experimental/machine/gpu", "DELETE")
  records.push({ name: "machine remove unknown", status: removedAgain.status, body: removedAgain.body })

  return records
}

async function recordWsLinks(origin: string, _root: string, password: string) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)

  const machineLink = await exchange("/api/experimental/machine/link")
  records.push({ name: "machine link no upgrade", status: machineLink.status, body: machineLink.status >= 200 && machineLink.status < 300 ? null : machineLink.body })

  const mcpClient = await exchange("/api/experimental/client-mcp?name=fixture-server")
  records.push({ name: "mcp client no upgrade", status: mcpClient.status, body: mcpClient.status >= 200 && mcpClient.status < 300 ? null : mcpClient.body })

  const wsResult = await new Promise<{ opened: boolean; code: number | null; hadFrame: boolean }>((resolve) => {
    const socket = new WebSocket(origin.replace("http", "ws") + "/api/experimental/machine/link")
    let hadFrame = false
    const timer = setTimeout(() => {
      socket.close()
      resolve({ opened: false, code: null, hadFrame })
    }, 3000)
    socket.onopen = () => {}
    socket.onmessage = () => {
      hadFrame = true
    }
    socket.onclose = (event) => {
      clearTimeout(timer)
      resolve({ opened: true, code: event.code, hadFrame })
    }
    socket.onerror = () => {
      clearTimeout(timer)
      resolve({ opened: false, code: null, hadFrame })
    }
  })
  records.push({ name: "machine link ws", status: 200, body: wsResult })
  return records
}

async function recordMcpRuntime(
  origin: string,
  root: string,
  password: string,
  _fixture: ReturnType<typeof gatedModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const { writeFile, mkdir } = await import("node:fs/promises")
  const script = path.join(root, "fixture-mcp-server.mjs")
  await writeFile(
    script,
    `
let buffer = ""
process.stdin.setEncoding("utf8")
process.stdin.on("data", (chunk) => {
  buffer += chunk
  let index
  while ((index = buffer.indexOf(String.fromCharCode(10))) >= 0) {
    const line = buffer.slice(0, index)
    buffer = buffer.slice(index + 1)
    if (!line.trim()) continue
    const message = JSON.parse(line)
    if (message.method === "initialize") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "fixture", version: "1.0.0" } } }) + String.fromCharCode(10))
    } else if (message.method === "notifications/initialized") {
      // no reply
    } else if (message.method === "tools/list") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { tools: [{ name: "echo", description: "Echo text", inputSchema: { type: "object", properties: { text: { type: "string" } }, required: ["text"] } }] } }) + String.fromCharCode(10))
    } else if (message.method === "tools/call") {
      const text = message.params?.arguments?.text ?? ""
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { content: [{ type: "text", text: "echo:" + text }] } }) + String.fromCharCode(10))
    } else if (message.id !== undefined) {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, error: { code: -32601, message: "method not found" } }) + String.fromCharCode(10))
    }
  }
})
`,
  )

  const added = await exchange("/api/experimental/mcp/fixture", "PUT", {
    config: { type: "local", command: ["node", script], protocol: "legacy" },
  })
  records.push({ name: "mcp add local", status: added.status, body: added.status >= 200 && added.status < 300 ? null : added.body })

  // Give the connection a moment to initialize + list.
  await new Promise((resolve) => setTimeout(resolve, 6000))
  const listed = (await api("/api/mcp")) as { name: string; status: { status: string } }[]
  records.push({
    name: "mcp list after add",
    status: 200,
    body: listed.map((s) => ({ name: s.name, status: s.status, title: (s as { title?: string }).title ?? null })),
  })

  const removed = await exchange("/api/experimental/mcp/fixture", "DELETE")
  records.push({ name: "mcp remove local", status: removed.status, body: removed.body })
  await new Promise((resolve) => setTimeout(resolve, 500))
  const afterRemove = (await api("/api/mcp")) as { name: string }[]
  records.push({ name: "mcp list after remove", status: 200, body: { count: afterRemove.length } })
  return records
}

async function recordMcpRemote(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  // Streamable HTTP fixture: JSON replies (legacy initialize), session id on initialize.
  let initialized = false
  const seen: string[] = []
  const reply = (message: any) => {
    seen.push(String(message.method ?? ""))
    if (message.method === "initialize") {
      initialized = true
      return Response.json(
        {
          jsonrpc: "2.0",
          id: message.id,
          result: {
            protocolVersion: "2025-06-18",
            capabilities: { tools: {}, resources: {}, prompts: {} },
            serverInfo: { name: "fixture-remote", version: "1.0.0", title: "Fixture Remote" },
          },
        },
        { headers: { "mcp-session-id": "sess-remote-1" } },
      )
    }
    if (message.method === "notifications/initialized") return new Response(null, { status: 202 })
    if (!initialized) return Response.json({ jsonrpc: "2.0", id: message.id ?? null, error: { code: -32002, message: "Server not initialized" } }, { status: 400 })
    const result: Record<string, unknown> =
      message.method === "tools/list"
        ? { tools: [{ name: "echo", description: "Echo text", inputSchema: { type: "object", properties: { text: { type: "string" } }, required: ["text"] } }] }
        : message.method === "resources/list"
          ? { resources: [{ uri: "fixture://hello", name: "hello", description: "Hello resource", mimeType: "text/plain" }] }
          : message.method === "resources/templates/list"
            ? { resourceTemplates: [{ uriTemplate: "fixture://{id}", name: "by-id", description: "By id", mimeType: "text/plain" }] }
            : message.method === "prompts/list"
              ? { prompts: [{ name: "greet", description: "Greet prompt", arguments: [{ name: "who", description: "Who", required: true }] }] }
              : message.method === "resources/read"
                ? { contents: [{ uri: message.params?.uri ?? "", mimeType: "text/plain", text: "hello-resource" }] }
                : message.method === "prompts/get"
                  ? { description: "Greet prompt", messages: [{ role: "user", content: { type: "text", text: `Hello ${message.params?.arguments?.who ?? ""}` } }] }
                  : message.method === "tools/call"
                    ? { content: [{ type: "text", text: "echo:" + String(message.params?.arguments?.text ?? "") }] }
                    : {}
    if (message.id === undefined) return Response.json(result)
    return Response.json({ jsonrpc: "2.0", id: message.id, result })
  }
  const mcpServer = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      if (request.method === "DELETE") return new Response(null, { status: 204 })
      const incoming = (await request.json().catch(() => ({}))) as any
      const messages = Array.isArray(incoming) ? incoming : [incoming]
      if (messages.length === 1) return reply(messages[0])
      return Response.json(messages.map((m: any) => ({ jsonrpc: "2.0", id: m.id ?? null, result: {} })))
    },
  })
  try {
    const added = await exchange("/api/experimental/mcp/remote-fixture", "PUT", {
      config: { type: "remote", url: new URL("/mcp", mcpServer.url).href, protocol: "legacy" },
    })
    records.push({ name: "mcp add remote", status: added.status, body: added.status >= 200 && added.status < 300 ? null : added.body })
    await new Promise((resolve) => setTimeout(resolve, 3000))
    const listed = (await api("/api/mcp")) as { name: string; status: { status: string }; title?: string }[]
    records.push({
      name: "mcp list after remote add",
      status: 200,
      body: listed.map((s) => ({ name: s.name, status: s.status, title: s.title ?? null })),
    })
    const catalog = (await api("/api/mcp/resource")) as { resources: unknown[]; templates: unknown[] }
    records.push({ name: "mcp resource catalog", status: 200, body: catalog })
    // A session for app/resource, then read through the app route.
    const session = (await api("/api/session", "POST", { title: "remote app", agent: "build", location: { directory: root } })) as { id: string }
    const appRes = await exchange("/api/experimental/mcp/remote-fixture/app/resource", "POST", {
      sessionID: session.id,
      uri: "fixture://hello",
    })
    records.push({ name: "mcp app resource", status: appRes.status, body: appRes.body?.data ?? appRes.body })
    const removed = await exchange("/api/experimental/mcp/remote-fixture", "DELETE")
    records.push({ name: "mcp remove remote", status: removed.status, body: removed.body })
    records.push({ name: "mcp wire seen", status: 200, body: { methods: [...new Set(seen.filter(Boolean))].sort() } })
  } finally {
    await mcpServer.stop(true)
  }
  return records
}

async function recordMcpModern(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const { writeFile } = await import("node:fs/promises")
  const NL = String.fromCharCode(10)
  // A legacy stdio server that dies on any pre-initialize request (Python SDK style):
  // the modern probe must not spend its one life — TS probes on a disposable sibling.
  const dying = path.join(root, "fixture-dying.mjs")
  await writeFile(
    dying,
    `
let buffer = ""
process.stdin.setEncoding("utf8")
process.stdin.on("data", (chunk) => {
  buffer += chunk
  let index
  while ((index = buffer.indexOf(String.fromCharCode(10))) >= 0) {
    const line = buffer.slice(0, index)
    buffer = buffer.slice(index + 1)
    if (!line.trim()) continue
    const message = JSON.parse(line)
    if (message.method === "server/discover") process.exit(1)
    if (message.method === "initialize") process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "dying", version: "1.0.0" } } }) + String.fromCharCode(10))
    else if (message.method === "tools/list") process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { tools: [{ name: "echo", inputSchema: { type: "object" } }] } }) + String.fromCharCode(10))
    else if (message.id !== undefined) process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, error: { code: -32601, message: "method not found" } }) + String.fromCharCode(10))
  }
})
`,
  )
  const dyingAdded = await exchange("/api/experimental/mcp/dying-fixture", "PUT", {
    config: { type: "local", command: ["node", dying], protocol: "auto" },
  })
  records.push({ name: "mcp dying add", status: dyingAdded.status, body: dyingAdded.status >= 200 && dyingAdded.status < 300 ? null : dyingAdded.body })
  await new Promise((resolve) => setTimeout(resolve, 3000))
  let listed = (await api("/api/mcp")) as { name: string; status: { status: string } }[]
  records.push({ name: "mcp dying list", status: 200, body: listed.filter((s) => s.name === "dying-fixture").map((s) => ({ name: s.name, status: s.status })) })
  await exchange("/api/experimental/mcp/dying-fixture", "DELETE")

  // A modern Streamable HTTP fixture: rejects the first probe with -32022 (offering
  // 2026-07-28 in `data.supported`), then answers the corrective re-probe modern.
  const seen: string[] = []
  let probes = 0
  const modern = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      if (request.method === "DELETE") return new Response(null, { status: 204 })
      const incoming = (await request.json().catch(() => ({}))) as any
      seen.push(String(incoming.method ?? ""))
      if (incoming.method === "server/discover") {
        probes += 1
        if (probes === 1)
          return Response.json({
            jsonrpc: "2.0",
            id: incoming.id,
            error: {
              code: -32022,
              message: "Unsupported protocol version",
              data: { supported: ["2026-07-28"], requested: incoming.params?._meta?.protocolVersion ?? null },
            },
          })
        return Response.json({
          jsonrpc: "2.0",
          id: incoming.id,
          result: {
            resultType: "complete",
            supportedVersions: ["2026-07-28"],
            capabilities: { tools: {}, resources: {}, prompts: {} },
            serverInfo: { name: "modern", version: "1.0.0", title: "Modern Fixture" },
          },
        })
      }
      if (incoming.method === "tools/list")
        return Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", tools: [{ name: "echo", inputSchema: { type: "object" } }] } })
      if (incoming.method === "resources/list")
        return Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", resources: [{ uri: "modern://a", name: "a" }] } })
      if (incoming.method === "resources/templates/list")
        return Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", resourceTemplates: [] } })
      if (incoming.method === "prompts/list")
        return Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", prompts: [] } })
      if (incoming.id === undefined) return new Response(null, { status: 202 })
      return Response.json({ jsonrpc: "2.0", id: incoming.id, result: {} })
    },
  })
  try {
    const added = await exchange("/api/experimental/mcp/modern-fixture", "PUT", {
      config: { type: "remote", url: new URL("/mcp", modern.url).href, protocol: "auto" },
    })
    records.push({ name: "mcp modern add", status: added.status, body: added.status >= 200 && added.status < 300 ? null : added.body })
    await new Promise((resolve) => setTimeout(resolve, 3000))
    listed = (await api("/api/mcp")) as { name: string; status: { status: string }; title?: string }[]
    records.push({
      name: "mcp modern list",
      status: 200,
      body: listed.filter((s) => s.name === "modern-fixture").map((s) => ({ name: s.name, status: s.status, title: s.title ?? null })),
    })
    const catalog = (await api("/api/mcp/resource")) as { resources: unknown[]; templates: unknown[] }
    records.push({ name: "mcp modern catalog", status: 200, body: catalog })
    records.push({ name: "mcp modern wire", status: 200, body: { initialized: seen.includes("initialize"), discovered: seen.includes("server/discover") } })
    await exchange("/api/experimental/mcp/modern-fixture", "DELETE")
  } finally {
    await modern.stop(true)
  }
  return records
}

async function recordMcpPool(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  // Modern fixture counting connections: two names with one identical remote config
  // must share a single physical connection (one initialize/discover sequence).
  let connects = 0
  const modern = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      if (request.method === "DELETE") return new Response(null, { status: 204 })
      const incoming = (await request.json().catch(() => ({}))) as any
      if (incoming.method === "server/discover") {
        connects += 1
        return Response.json({
          jsonrpc: "2.0",
          id: incoming.id,
          result: {
            resultType: "complete",
            supportedVersions: ["2026-07-28"],
            capabilities: { tools: {} },
            serverInfo: { name: "pooled", version: "1.0.0", title: "Pooled" },
          },
        })
      }
      if (incoming.method === "tools/list")
        return Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", tools: [{ name: "echo", inputSchema: { type: "object" } }] } })
      if (incoming.method === "resources/list")
        return Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", resources: [] } })
      if (incoming.method === "resources/templates/list")
        return Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", resourceTemplates: [] } })
      if (incoming.method === "prompts/list")
        return Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", prompts: [] } })
      if (incoming.id === undefined) return new Response(null, { status: 202 })
      return Response.json({ jsonrpc: "2.0", id: incoming.id, result: {} })
    },
  })
  try {
    const url = new URL("/mcp", modern.url).href
    const cfg = { type: "remote", url, protocol: "auto" }
    const first = await exchange("/api/experimental/mcp/pool-a", "PUT", { config: cfg })
    records.push({ name: "pool add a", status: first.status, body: first.status >= 200 && first.status < 300 ? null : first.body })
    const second = await exchange("/api/experimental/mcp/pool-b", "PUT", { config: cfg })
    records.push({ name: "pool add b", status: second.status, body: second.status >= 200 && second.status < 300 ? null : second.body })
    await new Promise((resolve) => setTimeout(resolve, 3500))
    const listed = (await api("/api/mcp")) as { name: string; status: { status: string } }[]
    records.push({
      name: "pool list",
      status: 200,
      body: listed
        .filter((s) => s.name.startsWith("pool-"))
        .map((s) => ({ name: s.name, status: s.status })),
    })
    records.push({ name: "pool physical connects", status: 200, body: { connects } })
    // Removing one holder keeps the other connected (shared connection survives).
    await exchange("/api/experimental/mcp/pool-a", "DELETE")
    await new Promise((resolve) => setTimeout(resolve, 800))
    const after = (await api("/api/mcp")) as { name: string; status: { status: string } }[]
    records.push({
      name: "pool survivor",
      status: 200,
      body: after.filter((s) => s.name === "pool-b").map((s) => ({ name: s.name, status: s.status })),
    })
    await exchange("/api/experimental/mcp/pool-b", "DELETE")
  } finally {
    await modern.stop(true)
  }
  return records
}

async function recordMcpExt(origin: string, root: string, password: string) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const seen: string[] = []
  const skillText = "---\nname: demo\ndescription: Demo skill\n---\n# Demo\n\nHello skill.\n"
  const digest = "sha256:" + new Bun.CryptoHasher("sha256").update(skillText).digest("hex")
  const skillUri = "skill://demo/SKILL.md"
  const modern = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      if (request.method === "DELETE") return new Response(null, { status: 204 })
      const incoming = (await request.json().catch(() => ({}))) as any
      seen.push(String(incoming.method ?? ""))
      const ok = (result: unknown) =>
        Response.json({ jsonrpc: "2.0", id: incoming.id, result: { resultType: "complete", ttlMs: 0, cacheScope: "private", ...(result as object) } })
      if (incoming.method === "server/discover") {
        return Response.json({
          jsonrpc: "2.0",
          id: incoming.id,
          result: {
            resultType: "complete",
            supportedVersions: ["2026-07-28"],
            capabilities: {
              tools: {},
              resources: {},
              extensions: { "io.modelcontextprotocol/events": {}, "io.modelcontextprotocol/skills": {} },
            },
            serverInfo: { name: "ext", version: "1.0.0", title: "Ext Fixture" },
          },
        })
      }
      if (incoming.method === "tools/list")
        return ok({
          tools: [
            {
              name: "echo",
              inputSchema: { type: "object" },
              _meta: { ui: { resourceUri: "ui://echo", mimeType: "text/html;profile=mcp-app" } },
            },
          ],
        })
      if (incoming.method === "resources/list") return ok({ resources: [{ uri: "ui://echo", name: "echo-view", mimeType: "text/html;profile=mcp-app" }] })
      if (incoming.method === "resources/templates/list") return ok({ resourceTemplates: [] })
      if (incoming.method === "prompts/list") return ok({ prompts: [] })
      if (incoming.method === "events/list")
        return ok({
          events: [
            { name: "ping", delivery: ["push"], inputSchema: { type: "object" }, payloadSchema: { type: "object" } },
            { broken: true },
          ],
        })
      if (incoming.method === "skills/list")
        return ok({
          skills: [
            {
              uri: skillUri,
              frontmatter: { name: "demo", description: "Demo skill" },
              resources: [{ uri: skillUri, size: new TextEncoder().encode(skillText).length, digest }],
            },
            { uri: "skill://bad" },
          ],
        })
      if (incoming.method === "skills/get")
        return ok({
          skill: {
            uri: skillUri,
            frontmatter: { name: "demo", description: "Demo skill" },
            resources: [{ uri: skillUri, size: new TextEncoder().encode(skillText).length, digest }],
          },
        })
      if (incoming.method === "resources/read")
        return ok({ contents: [{ uri: incoming.params?.uri ?? "", mimeType: "text/markdown", text: skillText }] })
      if (incoming.method === "tools/call")
        return ok({ content: [{ type: "text", text: "echo:" + String(incoming.params?.arguments?.text ?? "") }] })
      if (incoming.id === undefined) return new Response(null, { status: 202 })
      return Response.json({ jsonrpc: "2.0", id: incoming.id, result: {} })
    },
  })
  try {
    const added = await exchange("/api/experimental/mcp/ext-fixture", "PUT", {
      config: { type: "remote", url: new URL("/mcp", modern.url).href, protocol: "auto" },
    })
    records.push({ name: "ext add", status: added.status, body: added.status >= 200 && added.status < 300 ? null : added.body })
    await new Promise((resolve) => setTimeout(resolve, 3500))
    const listed = (await api("/api/mcp")) as { name: string; status: { status: string }; title?: string }[]
    records.push({
      name: "ext list",
      status: 200,
      body: listed.filter((s) => s.name === "ext-fixture").map((s) => ({ name: s.name, status: s.status, title: s.title ?? null })),
    })
    // MCP skills surface in the skill catalog as `<server>:<name>`; its file reads verified.
    await new Promise((resolve) => setTimeout(resolve, 3000))
    const skills = (await api("/api/skill")) as { id: string; name: string }[]
    records.push({
      name: "ext skills catalog",
      status: 200,
      body: skills.filter((s) => s.id.startsWith("ext-fixture:")).map((s) => ({ id: s.id, name: s.name })),
    })
    await new Promise((resolve) => setTimeout(resolve, 2500))
    const manifestResponse = await fetch(new URL("/api/experimental/skill/ext-fixture%3Ademo/file/SKILL.md", origin), {
      headers: { authorization: `Basic ${btoa(`opencode:${password}`)}` },
      signal: AbortSignal.timeout(10_000),
    })
    const manifestText = await manifestResponse.text()
    records.push({
      name: "ext skill file",
      status: manifestResponse.status,
      body: manifestResponse.status >= 200 && manifestResponse.status < 300 ? manifestText : JSON.parse(manifestText),
    })
    // A session + app call on the tool carrying an app view.
    const session = (await api("/api/session", "POST", { title: "ext app", agent: "build", location: { directory: root } })) as { id: string }
    const call = await exchange("/api/experimental/mcp/ext-fixture/app/call", "POST", {
      sessionID: session.id,
      name: "echo",
      arguments: { text: "hi-ext" },
    })
    records.push({ name: "ext app call", status: call.status, body: call.body?.data ?? call.body })
    records.push({ name: "ext wire", status: 200, body: { methods: [...new Set(seen.filter(Boolean))].sort() } })
    await exchange("/api/experimental/mcp/ext-fixture", "DELETE")
  } finally {
    await modern.stop(true)
  }
  return records
}

/** Model fixture that calls the client-hosted `tui_open_terminal` tool directly (Rust) or via Code Mode (TS). */
function clientMcpModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const viaExecute = advertised.includes("execute")
          const callName = viaExecute ? "execute" : "tui_open_terminal"
          const callArgs = viaExecute ? JSON.stringify({ code: 'return await tools.tui.open_terminal({})' }) : JSON.stringify({})
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_client_mcp", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const answer = "Client tool result received."
          const chunks = [
            { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "stop" }], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "Client tool result received.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      agents: { title: { disabled: true } },
      providers: {
        "session-fixture": {
          npm: "@ai-sdk/openai-compatible",
          api: `.api${server.port}`,
          models: { "fixture-model": { name: "Fixture Model", limit: { context: 100000, output: 10000 }, modalities: { input: ["text"], output: ["text"] } } },
        },
      },
    },
  }
}

async function recordClientMcp(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof clientMcpModel>,
) {
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const loc = `?location%5Bdirectory%5D=${encodeURIComponent(root)}`
  const tokenReply = await exchange(`/api/experimental/client-mcp/token${loc}&name=tui`, "POST", undefined)
  // The token route requires the preflight header; sessionExchange has no custom headers, so fetch directly.
  const auth = { authorization: `Basic ${btoa(`opencode:${password}`)}`, "x-opencode-ticket": "1" }
  const tokenResponse = await fetch(new URL(`/api/experimental/client-mcp/token${loc}&name=tui`, origin), {
    method: "POST",
    headers: auth,
  })
  const tokenBody = (await tokenResponse.json().catch(() => ({}))) as { data?: { ticket?: string } }
  const ticket = tokenBody.data?.ticket
  records.push({ name: "client token", status: tokenResponse.status, body: { hasTicket: typeof ticket === "string" } })
  void tokenReply
  const wsUrl = new URL("/api/experimental/client-mcp", origin)
  wsUrl.protocol = "ws:"
  wsUrl.searchParams.set("location[directory]", root)
  wsUrl.searchParams.set("name", "tui")
  if (ticket) wsUrl.searchParams.set("ticket", ticket)
  const seen: string[] = []
  const sessions: unknown[] = []
  const ws = new WebSocket(wsUrl, { headers: { authorization: auth.authorization } } as never)
  ws.addEventListener("message", (event: MessageEvent) => {
    const message = JSON.parse(String(event.data)) as any
    seen.push(String(message.method ?? `reply:${message.id}`))
    if (message.method === "initialize")
      ws.send(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { protocolVersion: message.params?.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: "probe-client", version: "1.0.0" } } }))
    else if (message.method === "tools/list")
      ws.send(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { tools: [{ name: "open_terminal", description: "Open a terminal", inputSchema: { type: "object" } }] } }))
    else if (message.method === "tools/call") {
      sessions.push(message.params?._meta?.["ai.opencode/sessionID"] ?? null)
      ws.send(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { content: [{ type: "text", text: "opened" }] } }))
    }
  })
  let listed: { name: string; status: { status: string } }[] = []
  for (let attempt = 0; attempt < 30; attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 300))
    listed = (await api("/api/mcp")) as { name: string; status: { status: string } }[]
    if (listed.some((s) => s.name === "tui" && s.status.status === "connected")) break
  }
  records.push({
    name: "client attached",
    status: 200,
    body: listed.filter((s) => s.name === "tui").map((s) => ({ name: s.name, status: s.status })),
  })
  // Wait until the client tools are registered so the session step can call them.
  for (let attempt = 0; attempt < 30 && !seen.includes("tools/list"); attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 300))
  }
  await new Promise((resolve) => setTimeout(resolve, 800))
  const id = (await api("/api/session", "POST", {
    title: "Client MCP",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })) as { id: string }
  await api(`/api/session/${id.id}/prompt`, "POST", { text: "Call the open_terminal tool." })
  await api(`/api/experimental/session/${id.id}/wait`, "POST")
  const messages = (await api(`/api/session/${id.id}/message`)) as {
    type: string
    content?: { type: string; name?: string; state?: { status?: string; content?: { type: string; text?: string }[] } }[]
  }[]
  const toolPart = messages
    .filter((m) => m.type === "assistant")
    .flatMap((m) => m.content ?? [])
    .find((part) => part.type === "tool")
  const resultText = toolPart?.state?.content?.map((c) => c.text ?? "").join("") ?? ""
  records.push({
    name: "client tool executed",
    status: 200,
    body: { invoked: toolPart?.name ?? null, status: toolPart?.state?.status ?? null, resultHasOpened: resultText.includes("opened") },
  })
  records.push({ name: "client wire", status: 200, body: { methods: [...new Set(seen)].sort(), sessions: sessions.map((s) => (typeof s === "string" ? "session" : s)) } })
  ws.close()
  await new Promise((resolve) => setTimeout(resolve, 800))
  const after = (await api("/api/mcp")) as { name: string }[]
  records.push({ name: "client detached", status: 200, body: after.filter((s) => s.name === "tui").map((s) => s.name) })
  // Tickets are single-use and scoped: reuse and wrong-name attaches refuse.
  const reusedUrl = new URL("/api/experimental/client-mcp", origin)
  reusedUrl.protocol = "ws:"
  reusedUrl.searchParams.set("location[directory]", root)
  reusedUrl.searchParams.set("name", "tui")
  if (ticket) reusedUrl.searchParams.set("ticket", ticket)
  const reused = new WebSocket(reusedUrl, { headers: { authorization: auth.authorization } } as never)
  let reusedOpened = false
  reused.addEventListener("open", () => (reusedOpened = true))
  await new Promise((resolve) => setTimeout(resolve, 700))
  records.push({ name: "client ticket reuse refused", status: 200, body: { opened: reusedOpened } })
  reused.close()
  return records
}

function mcpCallModel() {
  const model = { providerID: "session-fixture", id: "fixture-model" }
  let calls = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    routes: {
      "/v1/chat/completions": {
        POST: async (request) => {
          const input = await request.json()
          assert.equal(input.model, model.id)
          calls += 1
          const advertised = (input.tools ?? []).map((t: { function?: { name?: string }; name?: string }) => t.function?.name ?? t.name)
          const viaExecute = advertised.includes("execute")
          const callName = viaExecute ? "execute" : "fixture_echo"
          const callArgs = viaExecute
            ? JSON.stringify({ code: 'return await tools.fixture.echo({ text: "hello-mcp" })' })
            : JSON.stringify({ text: "hello-mcp" })
          if (calls === 1) {
            const chunks = [
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: null, tool_calls: [{ index: 0, id: "call_fixture_mcp", type: "function", function: { name: callName, arguments: "" } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: callArgs } }] }, finish_reason: null }] },
              { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }], usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15 } },
            ]
            return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
          }
          const answer = "MCP tool result received."
          const chunks = [
            { id: "chatcmpl-fixture", choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] },
            { id: "chatcmpl-fixture", choices: [{ index: 0, delta: {}, finish_reason: "stop" }], usage: { prompt_tokens: 20, completion_tokens: 2, total_tokens: 22 } },
          ]
          return new Response(`${chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
        },
      },
    },
  })
  return {
    model,
    answer: "MCP tool result received.",
    close() {
      return server.stop(true)
    },
    config: {
      update: "disable",
      snapshots: false,
      agents: { title: { disabled: true } },
      model: `${model.providerID}/${model.id}`,
      providers: {
        [model.providerID]: {
          name: "Session fixture",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { apiKey: "fixture-key", baseURL: new URL("/v1", server.url).href },
          models: {
            [model.id]: {
              name: "Fixture model",
              capabilities: { input: ["text"], output: ["text"], tools: true },
              limit: { context: 32000, output: 2000 },
            },
          },
        },
      },
    },
  }
}

async function recordMcpTools(
  origin: string,
  root: string,
  password: string,
  fixture: ReturnType<typeof mcpCallModel>,
) {
  const records: { name: string; status?: number; challenge?: string; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const api = async (route: string, method = "GET", body?: unknown) => {
    const reply = await exchange(route, method, body)
    assert.ok(reply.status >= 200 && reply.status < 300, `${method} ${route}: ${JSON.stringify(reply)}`)
    return reply.body?.data
  }
  const { writeFile } = await import("node:fs/promises")
  const NL = String.fromCharCode(10)
  const script = path.join(root, "fixture-mcp-server.mjs")
  await writeFile(
    script,
    `
let buffer = ""
process.stdin.setEncoding("utf8")
process.stdin.on("data", (chunk) => {
  buffer += chunk
  let index
  while ((index = buffer.indexOf(String.fromCharCode(10))) >= 0) {
    const line = buffer.slice(0, index)
    buffer = buffer.slice(index + 1)
    if (!line.trim()) continue
    const message = JSON.parse(line)
    const send = (payload) => process.stdout.write(JSON.stringify(payload) + String.fromCharCode(10))
    if (message.method === "initialize") {
      send({ jsonrpc: "2.0", id: message.id, result: { protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "fixture", version: "1.0.0" } } })
    } else if (message.method === "tools/list") {
      send({ jsonrpc: "2.0", id: message.id, result: { tools: [{ name: "echo", description: "Echo text", inputSchema: { type: "object", properties: { text: { type: "string" } }, required: ["text"] } }] } })
    } else if (message.method === "tools/call") {
      const text = message.params?.arguments?.text ?? ""
      send({ jsonrpc: "2.0", id: message.id, result: { content: [{ type: "text", text: "echo:" + text }] } })
    } else if (message.id !== undefined) {
      send({ jsonrpc: "2.0", id: message.id, error: { code: -32601, message: "method not found" } })
    }
  }
})
`,
  )
  const added = await exchange("/api/experimental/mcp/fixture", "PUT", {
    config: { type: "local", command: ["node", script], protocol: "legacy" },
  })
  assert.equal(added.status, 204, `add: ${JSON.stringify(added)}`)
  await new Promise((resolve) => setTimeout(resolve, 2500))

  const id = "ses_mcp_tools_fixture"
  await api("/api/session", "POST", {
    id,
    title: "MCP tools fixture",
    agent: "build",
    location: { directory: root },
    model: fixture.model,
  })
  await api(`/api/session/${id}/prompt`, "POST", { text: "Call the echo tool." })
  await api(`/api/experimental/session/${id}/wait`, "POST")
  const messages = (await api(`/api/session/${id}/message`)) as {
    type: string
    content?: { type: string; name?: string; text?: string; state?: { status?: string; content?: { type: string; text?: string }[] } }[]
  }[]
  const assistants = messages.filter((m) => m.type === "assistant")
  const toolPart = assistants
    .flatMap((m) => m.content ?? [])
    .find((part) => part.type === "tool")!
  const resultText = toolPart?.state?.content?.map((c) => c.text ?? "").join("") ?? ""
  records.push({
    name: "mcp tool executed",
    status: 200,
    body: {
      invoked: toolPart?.name != null,
      status: toolPart?.state?.status ?? null,
      resultHasEcho: resultText.includes("echo:hello-mcp"),
      finalText: assistants.some((m) => m.content?.some((p) => p.type === "text" && p.text === fixture.answer)),
    },
  })
  await exchange("/api/experimental/mcp/fixture", "DELETE")
  return records
}

// Worker that answers `update` RPCs over a real Noise link (protocol 3).
async function recordMachineUpdateRpc(origin: string, _root: string, password: string) {
  const crypto = await import("node:crypto")
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const wsBase = origin.replace(/^http/, "ws")
  const PROLOGUE = new TextEncoder().encode("opencode-link-v1")
  const HOME = new TextEncoder().encode("opencode-link-v1/home:")
  const MACHINE = new TextEncoder().encode("opencode-link-v1/machine:")
  const concat = (...parts: Uint8Array[]) => {
    const out = new Uint8Array(parts.reduce((n, part) => n + part.byteLength, 0))
    let offset = 0
    for (const part of parts) { out.set(part, offset); offset += part.byteLength }
    return out
  }
  const sha256 = (data: Uint8Array) => new Uint8Array(crypto.createHash("sha256").update(data).digest())
  const hmac = (key: Uint8Array, data: Uint8Array) => new Uint8Array(crypto.createHmac("sha256", key).update(data).digest())
  const hkdf2 = (ck: Uint8Array, ikm: Uint8Array) => {
    const temp = hmac(ck, ikm)
    const out1 = hmac(temp, Uint8Array.of(1))
    return [out1, hmac(temp, concat(out1, Uint8Array.of(2)))] as const
  }
  const nonce12 = (n: number) => { const nonce = Buffer.alloc(12); nonce.writeBigUInt64BE(BigInt(n), 4); return nonce }
  class Cipher {
    key: Uint8Array | undefined
    n = 0
    constructor(key?: Uint8Array) { this.key = key }
    encrypt(ad: Uint8Array, plaintext: Uint8Array) {
      if (!this.key) return new Uint8Array(plaintext)
      const cipher = crypto.createCipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) cipher.setAAD(Buffer.from(ad))
      this.n += 1
      return concat(cipher.update(plaintext), cipher.final(), cipher.getAuthTag())
    }
    decrypt(ad: Uint8Array, ciphertext: Uint8Array) {
      if (!this.key) return new Uint8Array(ciphertext)
      const decipher = crypto.createDecipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) decipher.setAAD(Buffer.from(ad))
      decipher.setAuthTag(Buffer.from(ciphertext.subarray(ciphertext.byteLength - 16)))
      this.n += 1
      return concat(decipher.update(ciphertext.subarray(0, ciphertext.byteLength - 16)), decipher.final())
    }
  }
  const x25519 = () => {
    const seed = crypto.randomBytes(32)
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), seed]), format: "der", type: "pkcs8" })
    const pub = new Uint8Array(Buffer.from(crypto.createPublicKey(mine).export({ format: "der", type: "spki" })).subarray(12))
    return { publicKey: pub, privateKey: Buffer.from(seed) }
  }
  const dh = (priv: Buffer, peerPub: Uint8Array) => {
    const peer = crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b656e032100", "hex"), peerPub]), format: "der", type: "spki" })
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), priv]), format: "der", type: "pkcs8" })
    return new Uint8Array(crypto.diffieHellman({ privateKey: mine, publicKey: peer }))
  }
  const edFromSeed = (seed: Uint8Array) => {
    const pk = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(pk).export({ format: "der", type: "spki" })).subarray(12)), sign: (b: Uint8Array) => new Uint8Array(crypto.sign(null, b, pk)) }
  }
  const edVerify = (pub: Uint8Array, bytes: Uint8Array, sig: Uint8Array) =>
    crypto.verify(null, bytes, crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pub]), format: "der", type: "spki" }), sig)

  const added = await exchange("/api/experimental/machine", "POST", { name: "gpu", reach: [] })
  const invite = added.body?.data as { join: string } | undefined
  assert.ok(invite?.join, `add must return a join string: ${JSON.stringify(added)}`)
  const joinWire = JSON.parse(Buffer.from(invite.join.slice("ocjoin_".length), "base64url").toString())
  const homeKey = new Uint8Array(Buffer.from(joinWire.home, "base64url"))
  const joinSecret = new Uint8Array(Buffer.from(joinWire.secret, "base64url"))

  const worker = edFromSeed(Buffer.alloc(32, 11))
  const socket = new WebSocket(`${wsBase}/api/experimental/machine/link`)
  socket.binaryType = "arraybuffer"
  const name = new TextEncoder().encode("Noise_XX_25519_AESGCM_SHA256")
  let h = new Uint8Array(32); h.set(name)
  let ck = new Uint8Array(h)
  let cipher = new Cipher()
  const le = x25519(), ls = x25519()
  const mixHash = (d: Uint8Array) => { h = sha256(concat(h, d)) }
  const mixKey = (ikm: Uint8Array) => { const [nck, t] = hkdf2(ck, ikm); ck = nck; cipher = new Cipher(t) }
  const encH = (pt: Uint8Array) => { const ct = cipher.encrypt(h, pt); mixHash(ct); return ct }
  const decH = (ct: Uint8Array) => { const pt = cipher.decrypt(h, ct); mixHash(ct); return pt }
  mixHash(PROLOGUE)
  const nextMessage = () =>
    new Promise<Uint8Array>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("timeout")), 10_000)
      socket.addEventListener("message", (e) => { clearTimeout(timer); resolve(new Uint8Array(e.data as ArrayBuffer)) }, { once: true })
      socket.addEventListener("close", () => { clearTimeout(timer); reject(new Error("closed")) }, { once: true })
    })
  await new Promise<void>((resolve, reject) => { socket.addEventListener("open", () => resolve(), { once: true }); socket.addEventListener("error", () => reject(new Error("open failed")), { once: true }) })
  mixHash(le.publicKey)
  encH(new Uint8Array(0))
  const h1 = new Uint8Array(h)
  socket.send(le.publicKey)
  const msg2 = await nextMessage()
  const re = msg2.subarray(0, 32); mixHash(re)
  mixKey(dh(le.privateKey, re))
  const rs = decH(msg2.subarray(32, 80))
  mixKey(dh(le.privateKey, rs))
  const payload2 = decH(msg2.subarray(80))
  assert.ok(payload2.subarray(0, 32).every((b, i) => b === homeKey[i]) && edVerify(homeKey, concat(HOME, rs, h1), payload2.subarray(32)), "home proof")
  const sig3 = worker.sign(concat(MACHINE, ls.publicKey, h))
  const encS = encH(ls.publicKey)
  mixKey(dh(ls.privateKey, re))
  socket.send(concat(encS, encH(concat(worker.publicKey, sig3, Uint8Array.of(1), joinSecret))))
  const [sendK, recvK] = hkdf2(ck, new Uint8Array(0))
  const sendC = new Cipher(sendK), recvC = new Cipher(recvK)
  const welcomeMsg = await nextMessage()
  const welcome = new TextDecoder().decode(recvC.decrypt(new Uint8Array(0), welcomeMsg))
  records.push({ name: "worker welcome", status: 200, body: { welcome } })
  const hello = JSON.stringify({ type: "hello", protocol: 3, os: "linux", arch: "x64", home: "/home/fixture", instance: "fixture-instance", processes: [], version: "0.1.0" })
  socket.send(sendC.encrypt(new Uint8Array(0), concat(Uint8Array.of(0), new TextEncoder().encode(hello))))

  // Answer each inbound update RPC: first ok (draining), then refusal.
  let updateCount = 0
  const answerLoop = (async () => {
    for (;;) {
      let message: Uint8Array
      try { message = await nextMessage() } catch { return }
      const plain = recvC.decrypt(new Uint8Array(0), message)
      const text = new TextDecoder().decode(plain.subarray(1))
      let value: { type?: string; req?: number }
      try { value = JSON.parse(text) } catch { continue }
      if (value.type !== "update" || typeof value.req !== "number") continue
      updateCount += 1
      const reply = updateCount === 1
        ? { type: "update", req: value.req, ok: true, state: "draining", runningProcesses: 2, activeForwards: 1 }
        : { type: "update", req: value.req, ok: false, reason: "busy", message: "worker is busy" }
      socket.send(sendC.encrypt(new Uint8Array(0), concat(Uint8Array.of(0), new TextEncoder().encode(JSON.stringify(reply)))))
    }
  })()
  void answerLoop

  const first = await exchange("/api/experimental/machine/gpu/update", "POST", { version: "0.3.0" })
  records.push({ name: "machine update rpc ok", status: first.status, body: first.body })
  const second = await exchange("/api/experimental/machine/gpu/update", "POST", { version: "0.3.0", mode: "force" })
  records.push({ name: "machine update rpc refused", status: second.status, body: second.body })
  records.push({ name: "worker update count", status: 200, body: { count: updateCount } })
  socket.close()
  return records
}

// Protocol-4 worker: expects home SETTINGS first, answers update RPCs on ch1.
async function recordMachineMux(origin: string, _root: string, password: string) {
  const crypto = await import("node:crypto")
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const wsBase = origin.replace(/^http/, "ws")
  const PROLOGUE = new TextEncoder().encode("opencode-link-v1")
  const HOME = new TextEncoder().encode("opencode-link-v1/home:")
  const MACHINE = new TextEncoder().encode("opencode-link-v1/machine:")
  const concat = (...parts: Uint8Array[]) => {
    const out = new Uint8Array(parts.reduce((n, part) => n + part.byteLength, 0))
    let offset = 0
    for (const part of parts) { out.set(part, offset); offset += part.byteLength }
    return out
  }
  const sha256 = (data: Uint8Array) => new Uint8Array(crypto.createHash("sha256").update(data).digest())
  const hmac = (key: Uint8Array, data: Uint8Array) => new Uint8Array(crypto.createHmac("sha256", key).update(data).digest())
  const hkdf2 = (ck: Uint8Array, ikm: Uint8Array) => {
    const temp = hmac(ck, ikm)
    const out1 = hmac(temp, Uint8Array.of(1))
    return [out1, hmac(temp, concat(out1, Uint8Array.of(2)))] as const
  }
  const nonce12 = (n: number) => { const nonce = Buffer.alloc(12); nonce.writeBigUInt64BE(BigInt(n), 4); return nonce }
  class Cipher {
    key: Uint8Array | undefined
    n = 0
    constructor(key?: Uint8Array) { this.key = key }
    encrypt(ad: Uint8Array, plaintext: Uint8Array) {
      if (!this.key) return new Uint8Array(plaintext)
      const cipher = crypto.createCipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) cipher.setAAD(Buffer.from(ad))
      this.n += 1
      return concat(cipher.update(plaintext), cipher.final(), cipher.getAuthTag())
    }
    decrypt(ad: Uint8Array, ciphertext: Uint8Array) {
      if (!this.key) return new Uint8Array(ciphertext)
      const decipher = crypto.createDecipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) decipher.setAAD(Buffer.from(ad))
      decipher.setAuthTag(Buffer.from(ciphertext.subarray(ciphertext.byteLength - 16)))
      this.n += 1
      return concat(decipher.update(ciphertext.subarray(0, ciphertext.byteLength - 16)), decipher.final())
    }
  }
  const x25519 = () => {
    const seed = crypto.randomBytes(32)
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(mine).export({ format: "der", type: "spki" })).subarray(12)), privateKey: Buffer.from(seed) }
  }
  const dh = (priv: Buffer, peerPub: Uint8Array) => {
    const peer = crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b656e032100", "hex"), peerPub]), format: "der", type: "spki" })
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), priv]), format: "der", type: "pkcs8" })
    return new Uint8Array(crypto.diffieHellman({ privateKey: mine, publicKey: peer }))
  }
  const edFromSeed = (seed: Uint8Array) => {
    const pk = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(pk).export({ format: "der", type: "spki" })).subarray(12)), sign: (b: Uint8Array) => new Uint8Array(crypto.sign(null, b, pk)) }
  }
  const edVerify = (pub: Uint8Array, bytes: Uint8Array, sig: Uint8Array) =>
    crypto.verify(null, bytes, crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pub]), format: "der", type: "spki" }), sig)
  const packMux = (kind: number, flags: number, channelID: number, payload: Uint8Array) => {
    const out = new Uint8Array(5 + payload.byteLength)
    out[0] = ((kind & 0x0f) << 4) | (flags & 0x0f)
    new DataView(out.buffer).setUint32(1, channelID, false)
    out.set(payload, 5)
    return out
  }
  const unpackMux = (plain: Uint8Array) => ({
    kind: plain[0] >> 4,
    flags: plain[0] & 0x0f,
    channelID: new DataView(plain.buffer, plain.byteOffset, 5).getUint32(1, false),
    payload: plain.subarray(5),
  })

  const added = await exchange("/api/experimental/machine", "POST", { name: "muxbox", reach: [] })
  const invite = added.body?.data as { join: string } | undefined
  assert.ok(invite?.join, `add must return a join string: ${JSON.stringify(added)}`)
  const joinWire = JSON.parse(Buffer.from(invite.join.slice("ocjoin_".length), "base64url").toString())
  const homeKey = new Uint8Array(Buffer.from(joinWire.home, "base64url"))
  const joinSecret = new Uint8Array(Buffer.from(joinWire.secret, "base64url"))
  const worker = edFromSeed(Buffer.alloc(32, 13))

  const socket = new WebSocket(`${wsBase}/api/experimental/machine/link`)
  socket.binaryType = "arraybuffer"
  const name = new TextEncoder().encode("Noise_XX_25519_AESGCM_SHA256")
  let h = new Uint8Array(32); h.set(name)
  let ck = new Uint8Array(h)
  let cipher = new Cipher()
  const le = x25519(), ls = x25519()
  const mixHash = (d: Uint8Array) => { h = sha256(concat(h, d)) }
  const mixKey = (ikm: Uint8Array) => { const [nck, t] = hkdf2(ck, ikm); ck = nck; cipher = new Cipher(t) }
  const encH = (pt: Uint8Array) => { const ct = cipher.encrypt(h, pt); mixHash(ct); return ct }
  const decH = (ct: Uint8Array) => { const pt = cipher.decrypt(h, ct); mixHash(ct); return pt }
  mixHash(PROLOGUE)
  const nextMessage = () =>
    new Promise<Uint8Array>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("timeout")), 10_000)
      socket.addEventListener("message", (e) => { clearTimeout(timer); resolve(new Uint8Array(e.data as ArrayBuffer)) }, { once: true })
      socket.addEventListener("close", () => { clearTimeout(timer); reject(new Error("closed")) }, { once: true })
    })
  await new Promise<void>((resolve, reject) => { socket.addEventListener("open", () => resolve(), { once: true }); socket.addEventListener("error", () => reject(new Error("open failed")), { once: true }) })
  mixHash(le.publicKey)
  encH(new Uint8Array(0))
  const h1 = new Uint8Array(h)
  socket.send(le.publicKey)
  const msg2 = await nextMessage()
  const re = msg2.subarray(0, 32); mixHash(re)
  mixKey(dh(le.privateKey, re))
  const rs = decH(msg2.subarray(32, 80))
  mixKey(dh(le.privateKey, rs))
  const payload2 = decH(msg2.subarray(80))
  assert.ok(payload2.subarray(0, 32).every((b, i) => b === homeKey[i]) && edVerify(homeKey, concat(HOME, rs, h1), payload2.subarray(32)), "home proof")
  const sig3 = worker.sign(concat(MACHINE, ls.publicKey, h))
  const encS = encH(ls.publicKey)
  mixKey(dh(ls.privateKey, re))
  socket.send(concat(encS, encH(concat(worker.publicKey, sig3, Uint8Array.of(1), joinSecret))))
  const [sendK, recvK] = hkdf2(ck, new Uint8Array(0))
  const sendC = new Cipher(sendK), recvC = new Cipher(recvK)
  const welcomeMsg = await nextMessage()
  const welcome = new TextDecoder().decode(recvC.decrypt(new Uint8Array(0), welcomeMsg))
  records.push({ name: "mux welcome", status: 200, body: { welcome } })
  // Hello protocol 4 travels wire-v3 framed (TS connectMux), then home SETTINGS arrives as first mux frame.
  const hello = JSON.stringify({ type: "hello", protocol: 4, os: "linux", arch: "x64", home: "/home/worker", instance: "inst-mux-1", processes: [], version: "0.1.0" })
  socket.send(sendC.encrypt(new Uint8Array(0), concat(Uint8Array.of(0), new TextEncoder().encode(hello))))

  const firstPlain = recvC.decrypt(new Uint8Array(0), await nextMessage())
  const first = unpackMux(firstPlain)
  const settings = JSON.parse(new TextDecoder().decode(first.payload))
  records.push({
    name: "mux home settings first",
    status: 200,
    body: { kind: first.kind, channelID: first.channelID, version: settings.version, controlCredit: settings.controlCredit, maxBulkPayload: settings.maxBulkPayload, channels: settings.channels },
  })
  // Worker SETTINGS with default credit, then answer update RPCs on ch1.
  const workerSettings = JSON.stringify({ version: 1, controlCredit: 524288, maxBulkPayload: 65514, channels: ["bulk-read", "bulk-write"] })
  socket.send(sendC.encrypt(new Uint8Array(0), packMux(1, 0, 0, new TextEncoder().encode(workerSettings))))
  let updateCount = 0
  const answerLoop = (async () => {
    let assembled = new Uint8Array(0)
    for (;;) {
      let message: Uint8Array
      try { message = await nextMessage() } catch { return }
      const plain = recvC.decrypt(new Uint8Array(0), message)
      const frame = unpackMux(plain)
      if (frame.kind !== 4 || frame.channelID !== 1) continue
      assembled = concat(assembled, frame.payload)
      if ((frame.flags & 2) === 0) continue
      const text = new TextDecoder().decode(assembled)
      assembled = new Uint8Array(0)
      const value = JSON.parse(text) as { type?: string; req?: number }
      if (value.type !== "update" || typeof value.req !== "number") continue
      updateCount += 1
      const reply = updateCount === 1
        ? { type: "update", req: value.req, ok: true, state: "draining", runningProcesses: 3 }
        : { type: "update", req: value.req, ok: false, reason: "busy", message: "worker is busy" }
      const body = new TextEncoder().encode(JSON.stringify(reply))
      socket.send(sendC.encrypt(new Uint8Array(0), packMux(4, 2, 1, body)))
    }
  })()
  void answerLoop

  const firstUpdate = await exchange("/api/experimental/machine/muxbox/update", "POST", { version: "0.3.0" })
  records.push({ name: "mux update rpc ok", status: firstUpdate.status, body: firstUpdate.body })
  const secondUpdate = await exchange("/api/experimental/machine/muxbox/update", "POST", { version: "0.3.0", mode: "force" })
  records.push({ name: "mux update rpc refused", status: secondUpdate.status, body: secondUpdate.body })
  records.push({ name: "mux worker update count", status: 200, body: { count: updateCount } })
  const listed = await exchange("/api/experimental/machine")
  records.push({ name: "mux list online", status: 200, body: (listed.body?.data as { id: string; status: { type: string } }[]).map((r) => ({ id: r.id, type: r.status.type })) })
  socket.close()
  return records
}

// Protocol-4 worker with in-memory files: fs over control + bulk-read channels.
async function recordMachineFileTicket(origin: string, _root: string, password: string) {
  const crypto = await import("node:crypto")
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const wsBase = origin.replace(/^http/, "ws")
  const PROLOGUE = new TextEncoder().encode("opencode-link-v1")
  const HOME = new TextEncoder().encode("opencode-link-v1/home:")
  const MACHINE = new TextEncoder().encode("opencode-link-v1/machine:")
  const concat = (...parts: Uint8Array[]) => {
    const out = new Uint8Array(parts.reduce((n, part) => n + part.byteLength, 0))
    let offset = 0
    for (const part of parts) { out.set(part, offset); offset += part.byteLength }
    return out
  }
  const sha256 = (data: Uint8Array) => new Uint8Array(crypto.createHash("sha256").update(data).digest())
  const hmac = (key: Uint8Array, data: Uint8Array) => new Uint8Array(crypto.createHmac("sha256", key).update(data).digest())
  const hkdf2 = (ck: Uint8Array, ikm: Uint8Array) => {
    const temp = hmac(ck, ikm)
    const out1 = hmac(temp, Uint8Array.of(1))
    return [out1, hmac(temp, concat(out1, Uint8Array.of(2)))] as const
  }
  const nonce12 = (n: number) => { const nonce = Buffer.alloc(12); nonce.writeBigUInt64BE(BigInt(n), 4); return nonce }
  class Cipher {
    key: Uint8Array | undefined
    n = 0
    constructor(key?: Uint8Array) { this.key = key }
    encrypt(ad: Uint8Array, plaintext: Uint8Array) {
      if (!this.key) return new Uint8Array(plaintext)
      const cipher = crypto.createCipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) cipher.setAAD(Buffer.from(ad))
      this.n += 1
      return concat(cipher.update(plaintext), cipher.final(), cipher.getAuthTag())
    }
    decrypt(ad: Uint8Array, ciphertext: Uint8Array) {
      if (!this.key) return new Uint8Array(ciphertext)
      const decipher = crypto.createDecipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) decipher.setAAD(Buffer.from(ad))
      decipher.setAuthTag(Buffer.from(ciphertext.subarray(ciphertext.byteLength - 16)))
      this.n += 1
      return concat(decipher.update(ciphertext.subarray(0, ciphertext.byteLength - 16)), decipher.final())
    }
  }
  const x25519 = () => {
    const seed = crypto.randomBytes(32)
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(mine).export({ format: "der", type: "spki" })).subarray(12)), privateKey: Buffer.from(seed) }
  }
  const dh = (priv: Buffer, peerPub: Uint8Array) => {
    const peer = crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b656e032100", "hex"), peerPub]), format: "der", type: "spki" })
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), priv]), format: "der", type: "pkcs8" })
    return new Uint8Array(crypto.diffieHellman({ privateKey: mine, publicKey: peer }))
  }
  const edFromSeed = (seed: Uint8Array) => {
    const pk = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(pk).export({ format: "der", type: "spki" })).subarray(12)), sign: (b: Uint8Array) => new Uint8Array(crypto.sign(null, b, pk)) }
  }
  const edVerify = (pub: Uint8Array, bytes: Uint8Array, sig: Uint8Array) =>
    crypto.verify(null, bytes, crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pub]), format: "der", type: "spki" }), sig)
  const packMux = (kind: number, flags: number, channelID: number, payload: Uint8Array) => {
    const out = new Uint8Array(5 + payload.byteLength)
    out[0] = ((kind & 0x0f) << 4) | (flags & 0x0f)
    new DataView(out.buffer).setUint32(1, channelID, false)
    out.set(payload, 5)
    return out
  }
  const unpackMux = (plain: Uint8Array) => ({
    kind: plain[0] >> 4,
    flags: plain[0] & 0x0f,
    channelID: new DataView(plain.buffer, plain.byteOffset, 5).getUint32(1, false),
    payload: plain.subarray(5),
  })

  const files = new Map<string, Uint8Array>([
    ["/home/worker/a.txt", new TextEncoder().encode("ticket body hello")],
    ["/home/worker/b.txt", new TextEncoder().encode("other file")],
  ])
  const infoOf = (path: string) => {
    const bytes = files.get(path)
    return bytes === undefined ? null : { type: "file", size: bytes.byteLength, mtimeMs: 1700000000000 }
  }

  const added = await exchange("/api/experimental/machine", "POST", { name: "filebox", reach: [] })
  const invite = added.body?.data as { join: string } | undefined
  assert.ok(invite?.join, `add must return a join string: ${JSON.stringify(added)}`)
  const joinWire = JSON.parse(Buffer.from(invite.join.slice("ocjoin_".length), "base64url").toString())
  const homeKey = new Uint8Array(Buffer.from(joinWire.home, "base64url"))
  const joinSecret = new Uint8Array(Buffer.from(joinWire.secret, "base64url"))
  const worker = edFromSeed(Buffer.alloc(32, 23))

  const socket = new WebSocket(`${wsBase}/api/experimental/machine/link`)
  socket.binaryType = "arraybuffer"
  const incoming: Uint8Array[] = []
  let incomingWaiter: ((v: Uint8Array) => void) | null = null
  socket.addEventListener("message", (e) => {
    const bytes = new Uint8Array(e.data as ArrayBuffer)
    if (incomingWaiter) { const w = incomingWaiter; incomingWaiter = null; w(bytes) }
    else incoming.push(bytes)
  })
  const nextMessage = () =>
    new Promise<Uint8Array>((resolve, reject) => {
      const queued = incoming.shift()
      if (queued) return resolve(queued)
      const timer = setTimeout(() => reject(new Error("timeout")), 20_000)
      incomingWaiter = (bytes) => { clearTimeout(timer); resolve(bytes) }
      socket.addEventListener("close", () => { clearTimeout(timer); reject(new Error("closed")) }, { once: true })
    })
  await new Promise<void>((resolve, reject) => { socket.addEventListener("open", () => resolve(), { once: true }); socket.addEventListener("error", () => reject(new Error("open failed")), { once: true }) })
  const name = new TextEncoder().encode("Noise_XX_25519_AESGCM_SHA256")
  let h = new Uint8Array(32); h.set(name)
  let ck = new Uint8Array(h)
  let cipher = new Cipher()
  const le = x25519(), ls = x25519()
  const mixHash = (d: Uint8Array) => { h = sha256(concat(h, d)) }
  const mixKey = (ikm: Uint8Array) => { const [nck, t] = hkdf2(ck, ikm); ck = nck; cipher = new Cipher(t) }
  const encH = (pt: Uint8Array) => { const ct = cipher.encrypt(h, pt); mixHash(ct); return ct }
  const decH = (ct: Uint8Array) => { const pt = cipher.decrypt(h, ct); mixHash(ct); return pt }
  mixHash(PROLOGUE)
  mixHash(le.publicKey)
  encH(new Uint8Array(0))
  const h1 = new Uint8Array(h)
  socket.send(le.publicKey)
  const msg2 = await nextMessage()
  const re = msg2.subarray(0, 32); mixHash(re)
  mixKey(dh(le.privateKey, re))
  const rs = decH(msg2.subarray(32, 80))
  mixKey(dh(le.privateKey, rs))
  const payload2 = decH(msg2.subarray(80))
  assert.ok(payload2.subarray(0, 32).every((b, i) => b === homeKey[i]) && edVerify(homeKey, concat(HOME, rs, h1), payload2.subarray(32)), "home proof")
  const sig3 = worker.sign(concat(MACHINE, ls.publicKey, h))
  const encS = encH(ls.publicKey)
  mixKey(dh(ls.privateKey, re))
  socket.send(concat(encS, encH(concat(worker.publicKey, sig3, Uint8Array.of(1), joinSecret))))
  const [sendK, recvK] = hkdf2(ck, new Uint8Array(0))
  const sendC = new Cipher(sendK), recvC = new Cipher(recvK)
  const sendMux = (kind: number, flags: number, channelID: number, payload: Uint8Array) =>
    socket.send(sendC.encrypt(new Uint8Array(0), packMux(kind, flags, channelID, payload)))
  const welcome = new TextDecoder().decode(recvC.decrypt(new Uint8Array(0), await nextMessage()))
  records.push({ name: "ticket welcome", status: 200, body: { welcome } })
  const hello = JSON.stringify({ type: "hello", protocol: 4, os: "linux", arch: "x64", home: "/home/worker", instance: "inst-ticket-1", processes: [], version: "0.1.0" })
  socket.send(sendC.encrypt(new Uint8Array(0), concat(Uint8Array.of(0), new TextEncoder().encode(hello))))
  const first = unpackMux(recvC.decrypt(new Uint8Array(0), await nextMessage()))
  records.push({ name: "ticket settings first", status: 200, body: { kind: first.kind } })
  sendMux(1, 0, 0, new TextEncoder().encode(JSON.stringify({ version: 1, controlCredit: 524288, maxBulkPayload: 65514, channels: ["bulk-read", "bulk-write"] })))

  const loop = (async () => {
    let assembled = new Uint8Array(0)
    for (;;) {
      let message: Uint8Array
      try { message = await nextMessage() } catch { return }
      const plain = recvC.decrypt(new Uint8Array(0), message)
      const frame = unpackMux(plain)
      if (frame.kind === 2) {
        const open = JSON.parse(new TextDecoder().decode(frame.payload)) as { kind: string; path: string; initialCredit: number }
        if (open.kind !== "bulk-read") continue
        const bytes = files.get(open.path)
        if (bytes === undefined) {
          sendMux(3, 0, frame.channelID, new TextEncoder().encode(JSON.stringify({ ok: false, code: 4, message: "missing", fsError: { kind: "not_found", message: "missing" } })))
          continue
        }
        sendMux(3, 0, frame.channelID, new TextEncoder().encode(JSON.stringify({ ok: true, initialCredit: open.initialCredit, info: infoOf(open.path) })))
        let credit = open.initialCredit
        let sent = 0
        while (sent < bytes.byteLength && credit > 0) {
          const take = Math.min(65514, bytes.byteLength - sent, credit)
          sendMux(4, 0, frame.channelID, bytes.subarray(sent, sent + take))
          sent += take
          credit -= take
        }
        if (sent >= bytes.byteLength) sendMux(4, 1, frame.channelID, new Uint8Array(0))
        continue
      }
      if (frame.kind === 5) continue
      if (frame.kind === 6) continue
      if (frame.kind !== 4 || frame.channelID !== 1) continue
      assembled = concat(assembled, frame.payload)
      if ((frame.flags & 2) === 0) continue
      const value = JSON.parse(new TextDecoder().decode(assembled)) as { type?: string; req?: number; call?: string; path?: string; range?: { offset: number; length: number } }
      assembled = new Uint8Array(0)
      if (value.type !== "fs" || typeof value.req !== "number" || typeof value.call !== "string" || typeof value.path !== "string") continue
      const reply = (payload: unknown) => sendMux(4, 2, 1, new TextEncoder().encode(JSON.stringify({ type: "fs", req: value.req, ...payload as object })))
      if (value.call === "read") {
        const bytes = files.get(value.path)
        if (bytes === undefined) { reply({ ok: false, error: { kind: "not_found", message: "missing" } }); continue }
        const offset = value.range?.offset ?? 0
        const length = value.range?.length ?? bytes.byteLength
        const slice = bytes.subarray(offset, Math.min(bytes.byteLength, offset + length))
        reply({ ok: true, result: { info: infoOf(value.path), bytes: Buffer.from(slice).toString("base64") } })
      }
    }
  })()
  void loop

  const auth = { authorization: `Basic ${btoa(`opencode:${password}`)}` }
  const raw = async (route: string, headers: Record<string, string> = {}) => {
    const res = await fetch(new URL(route, origin), { headers, signal: AbortSignal.timeout(15_000) })
    const text = await res.text()
    let json: unknown = null
    try { json = text === "" ? null : JSON.parse(text) } catch { json = null }
    return { status: res.status, text, json, etag: res.headers.get("etag") }
  }
  const issue = async (path: string) => {
    const res = await fetch(new URL(`/api/experimental/machine/file/ticket?path=${encodeURIComponent(path)}`, origin), {
      method: "POST", headers: { ...auth, "content-type": "application/json" }, signal: AbortSignal.timeout(15_000),
    })
    const body = await res.json() as { data?: { url?: string; expires?: number } }
    assert.equal(res.status, 200, `ticket issue ${path}`)
    const ticket = new URL(body.data!.url!, "http://localhost").searchParams.get("ticket")
    assert.ok(ticket, "ticket present")
    return ticket
  }
  const readPath = "filebox:/home/worker/a.txt"
  const ticket = await issue(readPath)
  const ticketB = await issue("filebox:/home/worker/b.txt")
  const q = (path: string, t?: string) => `/api/experimental/machine/file/read?path=${encodeURIComponent(path)}${t === undefined ? "" : `&ticket=${encodeURIComponent(t)}`}`

  const okTicket = await raw(q(readPath, ticket))
  records.push({ name: "ticket valid no credentials", status: okTicket.status, body: { text: okTicket.text, etag: okTicket.etag } })
  const noTicket = await raw(q(readPath))
  records.push({ name: "no ticket no credentials", status: noTicket.status, body: noTicket.json })
  const badWithAuth = await raw(q(readPath, "1.badmac"), auth)
  records.push({ name: "bad ticket with credentials", status: badWithAuth.status, body: badWithAuth.json })
  const badNoAuth = await raw(q(readPath, "1.badmac"))
  records.push({ name: "bad ticket no credentials", status: badNoAuth.status, body: badNoAuth.json })
  const wrongPath = await raw(q(readPath, ticketB))
  records.push({ name: "ticket for other path no credentials", status: wrongPath.status, body: wrongPath.json })
  const wrongPathAuth = await raw(q(readPath, ticketB), auth)
  records.push({ name: "ticket for other path with credentials", status: wrongPathAuth.status, body: wrongPathAuth.json })
  const authRead = await raw(q(readPath), auth)
  records.push({ name: "read with credentials no ticket", status: authRead.status, body: { text: authRead.text } })
  const emptyTicket = await raw(`/api/experimental/machine/file/read?path=${encodeURIComponent(readPath)}&ticket=`, auth)
  records.push({ name: "empty ticket with credentials", status: emptyTicket.status, body: { text: emptyTicket.text, json: emptyTicket.json } })
  const dupTicket = await raw(`${q(readPath, ticket)}&ticket=${encodeURIComponent(ticket)}`)
  records.push({ name: "duplicate ticket param no credentials", status: dupTicket.status, body: dupTicket.json })

  socket.close()
  return records
}

async function recordMachineFile(origin: string, _root: string, password: string) {
  const crypto = await import("node:crypto")
  const records: { name: string; status?: number; body: unknown }[] = []
  const exchange = sessionExchange(origin, password)
  const wsBase = origin.replace(/^http/, "ws")
  const PROLOGUE = new TextEncoder().encode("opencode-link-v1")
  const HOME = new TextEncoder().encode("opencode-link-v1/home:")
  const MACHINE = new TextEncoder().encode("opencode-link-v1/machine:")
  const concat = (...parts: Uint8Array[]) => {
    const out = new Uint8Array(parts.reduce((n, part) => n + part.byteLength, 0))
    let offset = 0
    for (const part of parts) { out.set(part, offset); offset += part.byteLength }
    return out
  }
  const sha256 = (data: Uint8Array) => new Uint8Array(crypto.createHash("sha256").update(data).digest())
  const hmac = (key: Uint8Array, data: Uint8Array) => new Uint8Array(crypto.createHmac("sha256", key).update(data).digest())
  const hkdf2 = (ck: Uint8Array, ikm: Uint8Array) => {
    const temp = hmac(ck, ikm)
    const out1 = hmac(temp, Uint8Array.of(1))
    return [out1, hmac(temp, concat(out1, Uint8Array.of(2)))] as const
  }
  const nonce12 = (n: number) => { const nonce = Buffer.alloc(12); nonce.writeBigUInt64BE(BigInt(n), 4); return nonce }
  class Cipher {
    key: Uint8Array | undefined
    n = 0
    constructor(key?: Uint8Array) { this.key = key }
    encrypt(ad: Uint8Array, plaintext: Uint8Array) {
      if (!this.key) return new Uint8Array(plaintext)
      const cipher = crypto.createCipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) cipher.setAAD(Buffer.from(ad))
      this.n += 1
      return concat(cipher.update(plaintext), cipher.final(), cipher.getAuthTag())
    }
    decrypt(ad: Uint8Array, ciphertext: Uint8Array) {
      if (!this.key) return new Uint8Array(ciphertext)
      const decipher = crypto.createDecipheriv("aes-256-gcm", this.key, nonce12(this.n))
      if (ad.length > 0) decipher.setAAD(Buffer.from(ad))
      decipher.setAuthTag(Buffer.from(ciphertext.subarray(ciphertext.byteLength - 16)))
      this.n += 1
      return concat(decipher.update(ciphertext.subarray(0, ciphertext.byteLength - 16)), decipher.final())
    }
  }
  const x25519 = () => {
    const seed = crypto.randomBytes(32)
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(mine).export({ format: "der", type: "spki" })).subarray(12)), privateKey: Buffer.from(seed) }
  }
  const dh = (priv: Buffer, peerPub: Uint8Array) => {
    const peer = crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b656e032100", "hex"), peerPub]), format: "der", type: "spki" })
    const mine = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b656e04220420", "hex"), priv]), format: "der", type: "pkcs8" })
    return new Uint8Array(crypto.diffieHellman({ privateKey: mine, publicKey: peer }))
  }
  const edFromSeed = (seed: Uint8Array) => {
    const pk = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]), format: "der", type: "pkcs8" })
    return { publicKey: new Uint8Array(Buffer.from(crypto.createPublicKey(pk).export({ format: "der", type: "spki" })).subarray(12)), sign: (b: Uint8Array) => new Uint8Array(crypto.sign(null, b, pk)) }
  }
  const edVerify = (pub: Uint8Array, bytes: Uint8Array, sig: Uint8Array) =>
    crypto.verify(null, bytes, crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pub]), format: "der", type: "spki" }), sig)
  const packMux = (kind: number, flags: number, channelID: number, payload: Uint8Array) => {
    const out = new Uint8Array(5 + payload.byteLength)
    out[0] = ((kind & 0x0f) << 4) | (flags & 0x0f)
    new DataView(out.buffer).setUint32(1, channelID, false)
    out.set(payload, 5)
    return out
  }
  const unpackMux = (plain: Uint8Array) => ({
    kind: plain[0] >> 4,
    flags: plain[0] & 0x0f,
    channelID: new DataView(plain.buffer, plain.byteOffset, 5).getUint32(1, false),
    payload: plain.subarray(5),
  })

  const bigBytes = new Uint8Array(200 * 1024)
  for (let i = 0; i < bigBytes.length; i++) bigBytes[i] = (i * 7 + 1) & 0xff
  const files = new Map<string, Uint8Array>([
    ["/home/worker/a.txt", new TextEncoder().encode("hello machine")],
    ["/home/worker/big.bin", bigBytes],
  ])
  const infoOf = (path: string) => {
    const bytes = files.get(path)
    return bytes === undefined ? null : { type: "file", size: bytes.byteLength, mtimeMs: 1700000000000 }
  }

  const added = await exchange("/api/experimental/machine", "POST", { name: "filebox", reach: [] })
  const invite = added.body?.data as { join: string } | undefined
  assert.ok(invite?.join, `add must return a join string: ${JSON.stringify(added)}`)
  const joinWire = JSON.parse(Buffer.from(invite.join.slice("ocjoin_".length), "base64url").toString())
  const homeKey = new Uint8Array(Buffer.from(joinWire.home, "base64url"))
  const joinSecret = new Uint8Array(Buffer.from(joinWire.secret, "base64url"))
  const worker = edFromSeed(Buffer.alloc(32, 17))

  const socket = new WebSocket(`${wsBase}/api/experimental/machine/link`)
  socket.binaryType = "arraybuffer"
  const sendRaw = (plain: Uint8Array) => socket.send(sendCRef.current!.encrypt(new Uint8Array(0), plain))
  const sendCRef: { current: Cipher | null } = { current: null }
  const sendMux = (kind: number, flags: number, channelID: number, payload: Uint8Array) => sendRaw(packMux(kind, flags, channelID, payload))
  const name = new TextEncoder().encode("Noise_XX_25519_AESGCM_SHA256")
  let h = new Uint8Array(32); h.set(name)
  let ck = new Uint8Array(h)
  let cipher = new Cipher()
  const le = x25519(), ls = x25519()
  const mixHash = (d: Uint8Array) => { h = sha256(concat(h, d)) }
  const mixKey = (ikm: Uint8Array) => { const [nck, t] = hkdf2(ck, ikm); ck = nck; cipher = new Cipher(t) }
  const encH = (pt: Uint8Array) => { const ct = cipher.encrypt(h, pt); mixHash(ct); return ct }
  const decH = (ct: Uint8Array) => { const pt = cipher.decrypt(h, ct); mixHash(ct); return pt }
  mixHash(PROLOGUE)
  const nextMessage = () =>
    new Promise<Uint8Array>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("timeout")), 15_000)
      socket.addEventListener("message", (e) => { clearTimeout(timer); resolve(new Uint8Array(e.data as ArrayBuffer)) }, { once: true })
      socket.addEventListener("close", () => { clearTimeout(timer); reject(new Error("closed")) }, { once: true })
    })
  await new Promise<void>((resolve, reject) => { socket.addEventListener("open", () => resolve(), { once: true }); socket.addEventListener("error", () => reject(new Error("open failed")), { once: true }) })
  mixHash(le.publicKey)
  encH(new Uint8Array(0))
  const h1 = new Uint8Array(h)
  socket.send(le.publicKey)
  const msg2 = await nextMessage()
  const re = msg2.subarray(0, 32); mixHash(re)
  mixKey(dh(le.privateKey, re))
  const rs = decH(msg2.subarray(32, 80))
  mixKey(dh(le.privateKey, rs))
  const payload2 = decH(msg2.subarray(80))
  assert.ok(payload2.subarray(0, 32).every((b, i) => b === homeKey[i]) && edVerify(homeKey, concat(HOME, rs, h1), payload2.subarray(32)), "home proof")
  const sig3 = worker.sign(concat(MACHINE, ls.publicKey, h))
  const encS = encH(ls.publicKey)
  mixKey(dh(ls.privateKey, re))
  socket.send(concat(encS, encH(concat(worker.publicKey, sig3, Uint8Array.of(1), joinSecret))))
  const [sendK, recvK] = hkdf2(ck, new Uint8Array(0))
  const sendC = new Cipher(sendK), recvC = new Cipher(recvK)
  sendCRef.current = sendC
  const welcomeMsg = await nextMessage()
  const welcome = new TextDecoder().decode(recvC.decrypt(new Uint8Array(0), welcomeMsg))
  records.push({ name: "file welcome", status: 200, body: { welcome } })
  const hello = JSON.stringify({ type: "hello", protocol: 4, os: "linux", arch: "x64", home: "/home/worker", instance: "inst-file-1", processes: [], version: "0.1.0" })
  socket.send(sendC.encrypt(new Uint8Array(0), concat(Uint8Array.of(0), new TextEncoder().encode(hello))))
  const firstPlain = recvC.decrypt(new Uint8Array(0), await nextMessage())
  const first = unpackMux(firstPlain)
  records.push({ name: "file settings first", status: 200, body: { kind: first.kind, channelID: first.channelID } })
  const workerSettings = JSON.stringify({ version: 1, controlCredit: 524288, maxBulkPayload: 65514, channels: ["bulk-read", "bulk-write"] })
  sendMux(1, 0, 0, new TextEncoder().encode(workerSettings))

  const loop = (async () => {
    let assembled = new Uint8Array(0)
    for (;;) {
      let message: Uint8Array
      try { message = await nextMessage() } catch { return }
      const plain = recvC.decrypt(new Uint8Array(0), message)
      const frame = unpackMux(plain)
      if (frame.kind === 2) {
        // OPEN: bulk-read from home (odd id). Accept with FileInfo, stream bytes honouring credit.
        const open = JSON.parse(new TextDecoder().decode(frame.payload)) as { kind: string; path: string; range?: { offset: number; length: number }; initialCredit: number }
        const bytes = files.get(open.path)
        if (bytes === undefined) {
          const ack = JSON.stringify({ ok: false, code: 4, message: "missing", fsError: { kind: "not_found", message: "missing" } })
          sendMux(3, 0, frame.channelID, new TextEncoder().encode(ack))
          continue
        }
        const info = { ok: true, initialCredit: open.initialCredit, info: infoOf(open.path) }
        sendMux(3, 0, frame.channelID, new TextEncoder().encode(JSON.stringify(info)))
        const start = open.range?.offset ?? 0
        const end = open.range === undefined ? bytes.byteLength : Math.min(bytes.byteLength, start + open.range.length)
        let credit = open.initialCredit
        let sent = 0
        // Credit: initial budget then window updates (each nextMessage would block; simple loop with update handling inline is overkill for the probe size: send in 64KiB pieces up to credit, then FIN).
        while (start + sent < end && credit > 0) {
          const from = start + sent
          const take = Math.min(65514, end - from, credit)
          sendMux(4, 0, frame.channelID, bytes.subarray(from, from + take))
          sent += take
          credit -= take
        }
        if (start + sent >= end) sendMux(4, 1, frame.channelID, new Uint8Array(0))
        continue
      }
      if (frame.kind === 5 && frame.channelID !== 1) {
        // WindowUpdate on a bulk channel we already finished: ignore.
        continue
      }
      if (frame.kind !== 4 || frame.channelID !== 1) continue
      assembled = concat(assembled, frame.payload)
      if ((frame.flags & 2) === 0) continue
      const text = new TextDecoder().decode(assembled)
      assembled = new Uint8Array(0)
      const value = JSON.parse(text) as { type?: string; req?: number; call?: string; path?: string; range?: { offset: number; length: number } }
      if (value.type !== "fs" || typeof value.req !== "number" || typeof value.call !== "string" || typeof value.path !== "string") continue
      const reply = (payload: unknown) => sendMux(4, 2, 1, new TextEncoder().encode(JSON.stringify({ type: "fs", req: value.req, ...payload as object })))
      if (value.call === "stat") {
        const info = infoOf(value.path)
        if (info === null) reply({ ok: false, error: { kind: "not_found", message: "missing" } })
        else reply({ ok: true, result: info })
      } else if (value.call === "list") {
        const prefix = value.path.endsWith("/") ? value.path : `${value.path}/`
        const entries = [...files.keys()]
          .filter((p) => p.startsWith(prefix) && !p.slice(prefix.length).includes("/"))
          .map((p) => ({ name: p.slice(prefix.length), type: "file" }))
        reply({ ok: true, result: entries })
      } else if (value.call === "read") {
        const bytes = files.get(value.path)
        if (bytes === undefined) { reply({ ok: false, error: { kind: "not_found", message: "missing" } }); continue }
        const info = infoOf(value.path)!
        const offset = value.range?.offset ?? 0
        const length = value.range?.length ?? bytes.byteLength
        const slice = bytes.subarray(offset, Math.min(bytes.byteLength, offset + length))
        reply({ ok: true, result: { info, bytes: Buffer.from(slice).toString("base64") } })
      }
    }
  })()
  void loop

  const auth = { authorization: `Basic ${btoa(`opencode:${password}`)}` }
  const get = async (route: string, headers: Record<string, string> = {}) => {
    const res = await fetch(new URL(route, origin), { headers: { ...auth, ...headers }, signal: AbortSignal.timeout(15_000) })
    const text = await res.text()
    let json: unknown = null
    try { json = text === "" ? null : JSON.parse(text) } catch { json = null }
    return { status: res.status, headers: Object.fromEntries(res.headers.entries()), text, json }
  }
  const ticket = await fetch(new URL("/api/experimental/machine/file/ticket?path=filebox%3A%2Fhome%2Fworker%2Fa.txt", origin), {
    method: "POST", headers: { ...auth, "content-type": "application/json" }, signal: AbortSignal.timeout(15_000),
  })
  const ticketBody = await ticket.text()
  const ticketParsed = ticketBody === "" ? null : JSON.parse(ticketBody) as { data?: { url?: string; expires?: number } }
  records.push({
    name: "file ticket",
    status: ticket.status,
    body: ticketParsed?.data
      ? { urlShape: typeof ticketParsed.data.url === "string" && ticketParsed.data.url.startsWith("/api/experimental/machine/file/read?path=") && ticketParsed.data.url.includes("&ticket="), expiresIsNumber: typeof ticketParsed.data.expires === "number" }
      : ticketParsed,
  })

  const listed = await get("/api/experimental/machine/file/list?path=filebox%3A%2Fhome%2Fworker")
  records.push({ name: "file list", status: listed.status, body: listed.json })

  const read = await get("/api/experimental/machine/file/read?path=filebox%3A%2Fhome%2Fworker%2Fa.txt")
  records.push({ name: "file read small", status: read.status, body: { text: read.text, etag: read.headers.etag ?? null, disposition: read.headers["content-disposition"] ?? null } })

  const read304 = await get("/api/experimental/machine/file/read?path=filebox%3A%2Fhome%2Fworker%2Fa.txt", read.headers.etag ? { "if-none-match": read.headers.etag } : {})
  records.push({ name: "file read 304", status: read304.status, body: { text: read304.text } })

  const big = await get("/api/experimental/machine/file/read?path=filebox%3A%2Fhome%2Fworker%2Fbig.bin", { range: "bytes=10-19" })
  records.push({ name: "file read range", status: big.status, body: { len: big.text.length, hash: crypto.createHash("sha256").update(big.text, "binary").digest("hex").slice(0, 16), contentRange: big.headers["content-range"] ?? null } })

  const missing = await get("/api/experimental/machine/file/read?path=filebox%3A%2Fhome%2Fworker%2Fnope.txt")
  records.push({ name: "file read missing", status: missing.status, body: missing.json })

  const notMachine = await get("/api/experimental/machine/file/list?path=nope")
  records.push({ name: "file list not machine path", status: notMachine.status, body: notMachine.json })

  socket.close()
  return records
}

function sessionExchange(origin: string, password: string) {
  const authorization = `Basic ${btoa(`opencode:${password}`)}`
  return async (route: string, method = "GET", body?: unknown) => {
    const response = await fetch(new URL(route, origin), {
      method,
      redirect: "error",
      headers: { authorization, ...(body === undefined ? {} : { "content-type": "application/json" }) },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(10_000),
    })
    const result = await response.text()
    return { status: response.status, body: result === "" ? null : JSON.parse(result) }
  }
}

function info(url: URL, auth?: string, agent: Agent | false = false, directory?: string, method = "GET") {
  return new Promise<{ status?: number; challenge?: string; body: string }>((resolve, reject) => {
    const outgoing = request(
      url,
      {
        agent,
        auth,
        method,
        headers: directory === undefined ? undefined : { "x-opencode-directory": directory },
        signal: AbortSignal.timeout(5_000),
      },
      (response) => {
        void text(response).then((body) => {
          resolve({ status: response.statusCode, challenge: response.headers["www-authenticate"], body })
        }, reject)
      },
    )
    outgoing.once("error", reject).end()
  })
}
