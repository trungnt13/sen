import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { lstat, mkdir, readFile, realpath } from "node:fs/promises";
import { subscribe } from "node:diagnostics_channel";
import http, { Agent as HttpAgent, request as httpRequest } from "node:http";
import http2 from "node:http2";
import https from "node:https";
import { register, syncBuiltinESMExports } from "node:module";
import { BlockList, isIP } from "node:net";
import { homedir } from "node:os";
import { isAbsolute, join, relative, sep } from "node:path";
import { fileURLToPath, pathToFileURL, urlToHttpOptions } from "node:url";
import { createInterface } from "node:readline";
import { duplexPair, pipeline } from "node:stream";
import { connect as tlsConnect } from "node:tls";

const minSdkMinor = 5;
const minSdkPatch = 2;
const terminalRunStatuses = new Set(["finished", "error", "cancelled", "expired"]);
const tokenSharingMs = 60_000;
const directAgent = new HttpAgent({ keepAlive: true });
const write = process.stdout.write.bind(process.stdout);
const emit = (frame) => write(JSON.stringify(frame) + "\n");
// SDK logs are not protocol frames and can contain provider or workspace details.
process.stdout.write = () => true;
process.stderr.write = () => true;
const apiKey = process.env.CURSOR_API_KEY;
delete process.env.CURSOR_API_KEY;
// Existing SDK installs keep their former location and override.
const sdkRoot = process.env.SEN_CURSOR_SDK_ROOT ?? process.env.ASM_CURSOR_SDK_ROOT ??
  ["sen", "asm"].map((name) => join(homedir(), ".local/share", name, "cursor-sdk"))
    .find((root) => existsSync(join(root, "node_modules/@cursor/sdk/package.json"))) ??
  join(homedir(), ".local/share/sen/cursor-sdk");
const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
let agent, active, bridge, baseInstructions, sdkVersion, durableSession;
let selection, effortId, effortChoices, baselineEffort, effectiveEffort;
let firstPrompt = true;
let resumedWithoutCheckpoint = false;

class Rejection extends Error {
  constructor(code) {
    super(code);
    this.code = code;
  }
}

function errorCode(error) {
  if (error instanceof Rejection) return error.code;
  if (error?.name === "AuthenticationError" || error?.code === "unauthenticated") return "authentication";
  if (error?.name === "RateLimitError" || error?.code === "resource_exhausted") return "usage_limit";
  const message = typeof error === "string" ? error : error?.message;
  if (error?.code === "ERR_STREAM_PREMATURE_CLOSE" || message === "ERR_STREAM_PREMATURE_CLOSE" ||
      message === "[unknown] Premature close" || message === "Premature close" ||
      message === "Stream ended without turnEnded — connection likely dropped mid-stream") return "response_stream_closed";
  if (["connection_stalled", "unavailable", "deadline_exceeded", "ECONNRESET"].includes(error?.code) ||
      /^(?:\[internal\] )?Connection to establish proxy tunnel timed out after \d+ms$/.test(message) ||
      /^(?:\[internal\] )?Proxy \S+ refused to tunnel to \S+: 5\d\d$/.test(message) ||
      message === "[aborted] read ECONNRESET" || message === "read ECONNRESET" ||
      error?.name === "NetworkError" || error?.name === "TimeoutError" ||
      (error?.name === "RetriableError" && error.isTransport === true)) return "network";
  return "sdk_error";
}

function reportFatalError(error) {
  emit({ type: "error", code: errorCode(error) });
  // A failed prewarm must not look reusable while idle sockets keep Node alive.
  if (!agent) process.exit(1);
  process.exitCode = 1;
  input.close();
}

process.on("uncaughtException", reportFatalError);
process.on("unhandledRejection", reportFatalError);

function ready() {
  emit({ type: "ready", id: agent.agentId, model: selection.id, effort: effectiveEffort,
    baselineEffort, effortChoices, resumedWithoutCheckpoint, version: sdkVersion });
}

function setEffort(value) {
  if (value !== null && !effortId) {
    if (value === "none") return;
    throw new Rejection("invalid_effort");
  }
  const effort = value ?? baselineEffort;
  if (effort !== null && !effortChoices.includes(effort)) throw new Rejection("invalid_effort");
  const params = selection.params.filter(({ id }) => id !== effortId);
  if (effortId && effort !== null) params.push({ id: effortId, value: effort });
  selection = { id: selection.id, params };
  effectiveEffort = effort;
}

async function request(path, body, signal) {
  const payload = JSON.stringify(body);
  // Keep the bearer and tool payload on loopback. Only SEN bounds tool execution.
  const response = await new Promise((resolve, reject) => {
    const request = httpRequest(bridge.url + path, {
      method: "POST", agent: directAgent, signal,
      headers: {
        "Content-Type": "application/json",
        "Content-Length": Buffer.byteLength(payload),
        Authorization: "Bearer " + bridge.token,
      },
    }, resolve);
    request.on("error", reject);
    request.end(payload);
  });
  try {
    if (response.statusCode !== 200) throw new Rejection("tool_boundary");
    const chunks = [];
    let bytes = 0;
    for await (const chunk of response) {
      bytes += chunk.length;
      if (bytes > 32 * 1024 * 1024) throw new Rejection("tool_boundary");
      chunks.push(chunk);
    }
    return JSON.parse(Buffer.concat(chunks).toString("utf8"));
  } finally {
    response.destroy();
  }
}

async function toolDefinitions(activeTurn) {
  const { tools } = await request("/tools", {}, AbortSignal.timeout(10000));
  if (!Array.isArray(tools) || !tools.length) throw new Rejection("tool_boundary");
  const entries = tools.map(({ name, description, inputSchema }) => {
    if (!/^[a-zA-Z0-9_-]{1,64}$/.test(name)) throw new Rejection("tool_boundary");
    return [name, {
      description,
      inputSchema,
      async execute(args) {
        if (!activeTurn || active !== activeTurn || activeTurn.cancelled || activeTurn.ended) {
          throw new Error("No active SEN tool turn.");
        }
        if (durableSession?.storeFailed) {
          throw new Error("Cursor checkpoint could not be saved. Stop without running more tools.");
        }
        try {
          const sample = activeTurn.summaryThrough === undefined ? activeTurn.sample :
            { ...activeTurn.sample, summaryThrough: activeTurn.summaryThrough };
          const result = await request("/call", { name, arguments: args, sample },
            activeTurn.stop.signal);
          if (!Array.isArray(result.content)) throw new Rejection("tool_boundary");
          if (result.mailBatch === true) activeTurn.receivedMailBatches++;
          return { content: result.content, isError: result.isError === true };
        } catch {
          throw new Error("SEN tool result unavailable; the action may already have taken effect.");
        }
      },
    }];
  });
  const customTools = Object.fromEntries(entries);
  if (entries.length !== Object.keys(customTools).length) throw new Rejection("tool_boundary");
  return customTools;
}

const incompatibleResolutionErrors = new Set([
  "ERR_PACKAGE_PATH_NOT_EXPORTED",
  "ERR_INVALID_PACKAGE_CONFIG",
  "ERR_INVALID_PACKAGE_TARGET",
  "ERR_INVALID_MODULE_SPECIFIER",
  "ERR_UNSUPPORTED_DIR_IMPORT",
]);

function isSupportedSdkVersion(version) {
  if (typeof version !== "string") return false;
  const match = /^1\.(\d+)\.(\d+)$/.exec(version);
  if (!match) return false;
  const minor = Number(match[1]);
  const patch = Number(match[2]);
  return minor > minSdkMinor || (minor === minSdkMinor && patch >= minSdkPatch);
}

function resolveSdkModuleUrl(realSdkRoot) {
  const hook =
    "let parentURL;" +
    "export function initialize(data) { parentURL = data.parentURL; }" +
    'export function resolve(specifier, context, nextResolve) { return specifier === "sen:cursor-sdk" ? nextResolve("@cursor/sdk", { ...context, parentURL }) : nextResolve(specifier, context); }';
  register("data:text/javascript," + encodeURIComponent(hook), import.meta.url, {
    data: { parentURL: pathToFileURL(join(realSdkRoot, "package.json")).href },
  });
  try {
    return import.meta.resolve("sen:cursor-sdk");
  } catch (error) {
    if (incompatibleResolutionErrors.has(error?.code)) throw new Rejection("sdk_version");
    throw error;
  }
}

function isPathWithinDirectory(root, target) {
  const rel = relative(root, target);
  return Boolean(rel) && rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel);
}

function isId(value) {
  return typeof value === "string" && value.length > 0;
}

function isLocalAgentId(id) {
  return isId(id) && !id.startsWith("bc-");
}

async function openDurableSession(sdk, root, resume) {
  if (typeof root !== "string" || !isAbsolute(root)) throw new Rejection("checkpoint");
  const cwd = join(root, "sdk-workspace");
  const storeDirectory = join(root, "sdk-store");
  try {
    for (const directory of [root, cwd, storeDirectory]) {
      if (!resume && directory !== root) await mkdir(directory, { mode: 0o700, recursive: true });
      const info = await lstat(directory);
      if (!info.isDirectory() || info.uid !== process.getuid() || (info.mode & 0o077) !== 0) {
        throw new Rejection("checkpoint");
      }
    }
  } catch {
    throw new Rejection("checkpoint");
  }
  const backingStore = new sdk.JsonlLocalAgentStore(storeDirectory);
  const session = { cwd, store: {
    persistRunEvents: backingStore.persistRunEvents,
    retainAgent: backingStore.retainAgent?.bind(backingStore),
  }, storeFailed: false };
  // SDK runs can finish even after a checkpoint persistence error. Do not publish an older root.
  for (const [name, methods] of Object.entries({
    agents: ["get", "create", "update", "delete", "list"],
    runs: ["get", "create", "update", "delete", "list"],
    checkpoints: ["get", "create", "update", "delete", "list"],
    runEvents: ["append", "list", "delete"],
  })) {
    const substore = backingStore[name];
    session.store[name] = Object.fromEntries(methods.map((method) => {
      if (typeof substore?.[method] !== "function") throw new Rejection("sdk_version");
      return [method, async (input) => {
        // Cursor awaits this append in its ordered update path. Run.stream()
        // can drain the same summary after later onDelta usage or turn-ended.
        if (name === "runEvents" && method === "append" && input.eventType === sdk.LOCAL_RUN_STREAM_EVENT_TYPE) {
          const event = input.payload;
          const turn = active;
          if (turn && event?.schemaVersion === sdk.LOCAL_RUN_STREAM_SCHEMA_VERSION &&
              event.type === "sdk_message" && event.runId === input.runId &&
              event.agentId === agent?.agentId && (!turn.run || turn.run.id === event.runId) &&
              event.message?.type === "summary" && event.message.status === "completed") {
            turn.summaryThrough = turn.sample?.index ?? 0;
            emit({ type: "cursor_context_summary", through_sample: turn.summaryThrough, fallback: event.message.fallback === true });
          }
        }
        try {
          return await substore[method](input);
        } catch (error) {
          session.storeFailed = true;
          throw error;
        }
      }];
    }));
  }
  return session;
}

async function savedAgent({ store, cwd }, agentId) {
  let saved;
  try {
    saved = await store.agents.get({ agentId });
  } catch {
    throw new Rejection("checkpoint");
  }
  if (saved?.agentId !== agentId || saved.cwd !== cwd) throw new Rejection("checkpoint");
  return saved;
}

async function savedRun({ store }, agentId, runId) {
  if (!isId(runId)) throw new Rejection("checkpoint");
  let run;
  try {
    run = await store.runs.get({ agentId, runId });
  } catch {
    throw new Rejection("checkpoint");
  }
  if (run?.agentId !== agentId || run.runId !== runId) throw new Rejection("checkpoint");
  return run;
}

async function checkpointRoot(session, agentId) {
  const saved = await savedAgent(session, agentId);
  if (saved.status !== "idle" || saved.activeRunId != null) throw new Rejection("checkpoint");
  return verifiedRoot(session, agentId, saved.latestCheckpoint);
}

async function retryCheckpointRoot(sdk, session, agentId) {
  let saved = await savedAgent(session, agentId);
  if (saved.status !== "idle" && saved.status !== "error" && saved.status !== "running") {
    throw new Rejection("checkpoint");
  }
  if (saved.activeRunId != null) {
    const run = await savedRun(session, agentId, saved.activeRunId);
    // The SDK writes the terminal run before clearing activeRunId and accepts a follow-up in that gap.
    if (!terminalRunStatuses.has(run.status)) {
      if (run.status !== "queued" || run.startedAt != null || saved.status !== "idle") {
        throw new Rejection("checkpoint");
      }
      // Under SEN's ownership lock, an idle queued run has no live executor: the SDK
      // persists the agent as running before execution and does not reconcile a never-started queue entry.
      if (typeof sdk.Agent.cancelRun !== "function") throw new Rejection("sdk_version");
      await sdk.Agent.cancelRun(run.runId, { runtime: "local", cwd: session.cwd, store: session.store });
      saved = await savedAgent(session, agentId);
      if (saved.status !== "idle" || saved.activeRunId != null) throw new Rejection("checkpoint");
    }
  } else if (saved.status === "running") {
    throw new Rejection("checkpoint");
  }
  return saved.latestCheckpoint == null ? null : verifiedRoot(session, agentId, saved.latestCheckpoint);
}

async function verifiedRoot(session, agentId, ref) {
  if (ref?.schemaVersion !== 1 || !isId(ref.rootBlobId)) throw new Rejection("checkpoint");
  let blob;
  try {
    blob = await session.store.checkpoints.get({ agentId, blobId: ref.rootBlobId });
  } catch {
    throw new Rejection("checkpoint");
  }
  // Schema 1 uses the SHA-256 of the checkpoint bytes as its root blob ID.
  if (!(blob instanceof Uint8Array) || !blob.byteLength ||
      createHash("sha256").update(blob).digest("hex") !== ref.rootBlobId) throw new Rejection("checkpoint");
  return ref.rootBlobId;
}

async function completedCheckpoint(run, result) {
  const agentId = agent.agentId;
  if (durableSession.storeFailed || run.agentId !== agentId || run.id !== result.id) {
    throw new Rejection("checkpoint");
  }
  const root = await checkpointRoot(durableSession, agentId);
  const persisted = await savedRun(durableSession, agentId, run.id);
  // The SDK initializes a run's latest checkpoint from its start checkpoint.
  if (persisted.status !== "finished" || persisted.latestCheckpointRef?.schemaVersion !== 1 ||
      persisted.latestCheckpointRef.rootBlobId !== root || persisted.startCheckpointRef?.rootBlobId === root) {
    throw new Rejection("checkpoint");
  }
  return root;
}

async function loadSdk() {
  emit({ type: "setup_phase", phase: "sdk_import" });
  if (!apiKey) throw new Rejection("authentication");
  if (!isAbsolute(sdkRoot)) throw new Rejection("sdk_missing");
  const httpsProxy = process.env.https_proxy || process.env.HTTPS_PROXY;
  if (httpsProxy) configureProxy(httpsProxy);
  shareTokenExchange();
  const packageDir = join(sdkRoot, "node_modules/@cursor/sdk");
  let sdk;
  try {
    const metadata = JSON.parse(await readFile(join(packageDir, "package.json"), "utf8"));
    if (!metadata || typeof metadata !== "object" || metadata.name !== "@cursor/sdk" || !isSupportedSdkVersion(metadata.version)) {
      throw new Rejection("sdk_version");
    }
    const [realSdkRoot, realPackageDir] = await Promise.all([realpath(sdkRoot), realpath(packageDir)]);
    const resolvedUrl = resolveSdkModuleUrl(realSdkRoot);
    if (!resolvedUrl.startsWith("file:")) throw new Rejection("sdk_version");
    const entryPath = await realpath(fileURLToPath(resolvedUrl));
    if (!isPathWithinDirectory(realPackageDir, entryPath)) throw new Rejection("sdk_version");
    sdk = await import(pathToFileURL(entryPath).href);
    if (
      typeof sdk?.Cursor?.models?.list !== "function" ||
      typeof sdk?.Agent?.create !== "function" ||
      typeof sdk?.Agent?.resume !== "function" ||
      typeof sdk?.emptyFs !== "function" ||
      typeof sdk?.JsonlLocalAgentStore !== "function"
    ) {
      throw new Rejection("sdk_version");
    }
    sdkVersion = metadata.version;
  } catch (error) {
    throw error instanceof Rejection ? error : new Rejection("sdk_missing");
  }
  emit({ type: "setup_phase", phase: "model_list" });
  return { sdk, models: await sdk.Cursor.models.list({ apiKey }) };
}

async function init(frame) {
  const { sdk, models } = await loaded;
  emit({ type: "setup_phase", phase: "local_setup" });
  process.chdir(frame.bridgeDirectory);
  bridge = JSON.parse(await readFile(join(frame.bridgeDirectory, "descriptor.json"), "utf8"));
  if (!/^http:\/\/127\.0\.0\.1:[0-9]+$/.test(bridge.url) ||
      typeof bridge.token !== "string") throw new Rejection("tool_boundary");
  // Check authenticated discovery before accepting input. Bind fresh callbacks
  // to each actual send; startup never gets tool execution authority.
  await toolDefinitions(null);
  const resume = frame.resume;
  frame.storeDirectory ??= frame.bridgeDirectory;
  if (resume != null && (frame.storeDirectory == null || !isLocalAgentId(resume.agentId) ||
      !(resume.kind === "retry" || (resume.kind === "clean" && isId(resume.checkpoint))))) {
    throw new Rejection("checkpoint");
  }
  if (frame.storeDirectory != null) {
    durableSession = await openDurableSession(sdk, frame.storeDirectory, resume);
    if (resume?.kind === "clean" && (await checkpointRoot(durableSession, resume.agentId)) !== resume.checkpoint) {
      throw new Rejection("checkpoint");
    }
    if (resume?.kind === "retry") await savedAgent(durableSession, resume.agentId);
  }
  const parsed = /^([^\[\]]+)(?:\[([^\[\]]+)\])?$/.exec(frame.model);
  if (!parsed) throw new Rejection("invalid_model");
  const id = parsed[1];
  const catalog = models.find((model) => model.id === id) ??
    (id === "auto" ? models.find((model) => model.id === "default") : undefined);
  if (!catalog) throw new Rejection("invalid_model");
  const params = (parsed[2]?.split(",") ?? []).map((param) => {
    const [id, value, extra] = param.split("=");
    if (extra !== undefined || !catalog.parameters?.some((option) => option.id === id &&
        option.values.some((entry) => entry.value === value))) throw new Rejection("invalid_model");
    return { id, value };
  });
  if (new Set(params.map(({ id }) => id)).size !== params.length) throw new Rejection("invalid_model");
  selection = { id: catalog.id, params };
  const effortOption = ["thought_level", "reasoning_effort", "reasoning", "effort"]
    .map((id) => catalog.parameters?.find((option) => option.id === id))
    .find(Boolean);
  effortId = effortOption?.id;
  effortChoices = [...new Set(effortOption?.values.map(({ value }) => value) ?? [])];
  const defaultParams = catalog.variants?.find((variant) => variant.isDefault)?.params;
  baselineEffort = (params.find(({ id }) => id === effortId) ??
    defaultParams?.find(({ id }) => id === effortId))?.value ?? null;
  effectiveEffort = baselineEffort;
  setEffort(frame.effort ?? null);

  const cwd = durableSession?.cwd ?? join(frame.bridgeDirectory, "sdk-workspace");
  if (!durableSession) await mkdir(cwd, { mode: 0o700 });
  const options = {
    apiKey, model: selection, tools: ["mcp"], mcpServers: {},
    local: {
      cwd, fs: sdk.emptyFs(), settingSources: [], enableAgentRetries: true,
      onConnectionStateChange({ state, attempt }) {
        if (active && !active.cancelled && !active.ended) {
          emit({ type: "connection", attempt: state === "reconnecting" ? attempt : undefined });
        }
      },
      store: durableSession?.store ?? new sdk.JsonlLocalAgentStore(join(frame.bridgeDirectory, "sdk-store")),
    },
  };
  if (resume) {
    emit({ type: "setup_phase", phase: "agent_resume" });
    // Let the SDK close orphaned runs; it does not preempt live owners.
    agent = await sdk.Agent.resume(resume.agentId, options);
    if (agent.agentId !== resume.agentId) throw new Rejection("checkpoint");
    const retry = resume.kind === "retry";
    const root = retry ? await retryCheckpointRoot(sdk, durableSession, resume.agentId) :
      await checkpointRoot(durableSession, resume.agentId);
    if (!retry && root !== resume.checkpoint) throw new Rejection("checkpoint");
    // The base instructions were not saved if the agent has no checkpoint.
    firstPrompt = root === null;
    resumedWithoutCheckpoint = retry && firstPrompt;
  } else {
    emit({ type: "setup_phase", phase: "agent_create" });
    agent = await sdk.Agent.create(options);
  }
  if (firstPrompt) baseInstructions = frame.systemInstructions;
  if (!isLocalAgentId(agent.agentId) || durableSession?.storeFailed) throw new Rejection("checkpoint");
  if (agent.model?.id !== selection.id) throw new Rejection("invalid_model");
  ready();
}

// The SDK exchanges the API key again for each internal client. Share a usable token briefly.
// A rejected token must not survive, because the SDK then asks for a new one.
function shareTokenExchange() {
  const fetch = globalThis.fetch;
  let shared, sharedUntil = 0;
  const observe = (status) => {
    if (status === 401) sharedUntil = 0;
  };
  subscribe("http.client.response.finish", ({ response }) => observe(response.statusCode));
  subscribe("undici:request:headers", ({ response }) => observe(response.statusCode));
  const connect = http2.connect;
  http2.connect = (...args) => {
    const session = connect(...args);
    const request = session.request;
    session.request = (...requestArgs) => request.apply(session, requestArgs)
      .once("response", (headers) => observe(headers[":status"]));
    return session;
  };
  syncBuiltinESMExports();
  globalThis.fetch = async (url, options) => {
    // A caller with its own deadline keeps its own request.
    if (!String(url).endsWith("/auth/exchange_user_api_key") || options?.signal) return fetch(url, options);
    if (Date.now() >= sharedUntil) {
      sharedUntil = Date.now() + tokenSharingMs;
      const exchange = shared = (async () => {
        let usable = false;
        try {
          const response = await fetch(url, options);
          const body = await response.text();
          usable = response.ok && hasAccessToken(body);
          return { body, status: response.status, headers: response.headers };
        } finally {
          if (!usable && shared === exchange) sharedUntil = 0;
        }
      })();
    }
    const { body, ...response } = await shared;
    return new Response(body, response);
  };
}

function hasAccessToken(body) {
  try {
    return isId(JSON.parse(body).accessToken);
  } catch {
    return false;
  }
}

function configureProxy(httpsProxy) {
  if (typeof http.setGlobalProxyFromEnv !== "function") throw new Rejection("proxy_node");
  const httpProxy = process.env.http_proxy || process.env.HTTP_PROXY || httpsProxy;
  const bypass = proxyExclusions(process.env.NO_PROXY ?? process.env.no_proxy ?? "");
  delete process.env.NO_PROXY;
  delete process.env.no_proxy;
  try {
    const env = { https_proxy: proxyUrl(httpsProxy), http_proxy: proxyUrl(httpProxy) };
    configureProxyDispatcher(env, bypass);
    // Node uses the agent timeout for CONNECT and idle pooled sockets. Explicit request timeouts win.
    https.globalAgent.options.timeout = 15_000;
    if (bypass) routeProxyExclusions(bypass);
  } catch (error) {
    throw error instanceof Rejection ? error : new Rejection("proxy_config");
  }
  const connect = http2.connect;
  // Node's proxy support does not cover HTTP/2. Only explicit exclusions may connect directly.
  http2.connect = (authority, ...args) => {
    if (bypass?.(URL.parse(authority)?.hostname)) return connect(authority, ...args);
    const [options, listener] = typeof args[0] === "function" ? [undefined, args[0]] : args;
    return connect(authority, { ...options, createConnection: ({ hostname, port }) => tlsConnect({
      socket: proxyTunnel(httpsProxy, hostname + ":" + (port || 443)),
      servername: hostname, ALPNProtocols: ["h2"],
    }) }, listener);
  };
  syncBuiltinESMExports();
}

// Returns at once because HTTP/2 needs its socket before the proxy can answer CONNECT.
function proxyTunnel(proxy, target) {
  const [near, far] = duplexPair();
  const { auth, ...options } = urlToHttpOptions(new URL(proxy));
  const headers = { Host: target };
  if (auth) headers["Proxy-Authorization"] = "Basic " + Buffer.from(auth).toString("base64");
  const request = (options.protocol === "https:" ? https : http).request({
    ...options, method: "CONNECT", path: target, headers, agent: false,
    // Node would otherwise check an HTTPS proxy's certificate against the Host header.
    servername: isIP(options.hostname) ? "" : options.hostname,
  });
  const deadline = setTimeout(() => request.destroy(
    new Error("Connection to establish proxy tunnel timed out after 15000ms")), 15_000);
  request.on("error", (error) => near.destroy(error));
  request.on("connect", (response, socket, head) => {
    if (response.statusCode !== 200) {
      socket.destroy();
      // The SDK reads this wording and status to decide whether to retry.
      near.destroy(new Error(
        "Proxy " + options.hostname + " refused to tunnel to " + target + ": " + response.statusCode));
      return;
    }
    clearTimeout(deadline);
    socket.setNoDelay(true);
    socket.setKeepAlive(true, 30_000);
    if (head.length) socket.unshift(head);
    pipeline(far, socket, far, (error) => near.destroy(error ?? undefined));
  });
  near.on("close", () => {
    clearTimeout(deadline);
    request.destroy();
    far.destroy();
  });
  request.end();
  return near;
}

function proxyUrl(value) {
  const url = URL.parse(value);
  if (url?.protocol !== "http:" && url?.protocol !== "https:") throw new Rejection("proxy_config");
  return url.href;
}

function configureProxyDispatcher(env, bypass) {
  // Undici publishes its bundled dispatcher under .2, or .1 on older Node versions.
  const modern = Symbol.for("undici.globalDispatcher.2");
  const legacy = Symbol.for("undici.globalDispatcher.1");
  if (bypass) http.setGlobalProxyFromEnv({ ...env, no_proxy: "*" });
  const modernBefore = globalThis[modern];
  const legacyBefore = globalThis[legacy];
  http.setGlobalProxyFromEnv(env);
  const slot = modernBefore === globalThis[modern] ? legacy : modern;
  const direct = slot === modern ? modernBefore : legacyBefore;
  const proxy = globalThis[slot];
  if (typeof proxy?.dispatch !== "function" || direct === proxy || (bypass && typeof direct?.dispatch !== "function")) {
    throw new Rejection("proxy_node");
  }
  // Node's proxy setter has no transport options. Reuse its dispatcher type, but
  // disable ALPN HTTP/2 both to an HTTPS proxy and inside the CONNECT tunnel.
  const http1Proxy = new proxy.constructor({
    httpProxy: env.http_proxy, httpsProxy: env.https_proxy, noProxy: "",
    proxyTls: { allowH2: false }, requestTls: { allowH2: false },
  });
  proxy.dispatch = (options, handler) => bypass?.(URL.parse(options.origin)?.hostname)
    ? direct.dispatch(options, handler) : http1Proxy.dispatch(options, handler);
}

function routeProxyExclusions(bypass) {
  for (const [client, agent] of [[http, directAgent], [https, new https.Agent({ keepAlive: true })]]) {
    const request = client.request;
    client.request = (input, options, callback) => {
      const url = typeof input === "string" ? new URL(input) : input instanceof URL ? input : undefined;
      const overrides = url && typeof options !== "function" ? options : undefined;
      const requestOptions = url ? { ...urlToHttpOptions(url), ...overrides } : input;
      // Node adds proxy credentials during ClientRequest construction, before Agent.addRequest.
      if (!requestOptions?.socketPath && bypass(requestOptions?.hostname || requestOptions?.host) &&
          (requestOptions.agent === undefined || requestOptions.agent === client.globalAgent)) {
        return request({ ...requestOptions, agent }, url && typeof options !== "function" ? callback : options);
      }
      return request(input, options, callback);
    };
    client.get = (...args) => {
      const request = client.request(...args);
      request.end();
      return request;
    };
  }
}

function proxyExclusions(value) {
  const entries = value.split(",").map((entry) => entry.trim()).filter(Boolean);
  if (!entries.length) return undefined;
  const allDomains = entries.includes("*");
  const domains = [];
  // Keep the address families separate: BlockList otherwise matches IPv4-mapped IPv6.
  const ipv4 = new BlockList();
  const ipv6 = new BlockList();
  for (const entry of entries) {
    const [address, prefix, extra] = entry.split("/");
    if (address.includes("%")) continue;
    const version = isIP(address);
    if (!version) {
      if (prefix === undefined && entry !== "*") domains.push(entry.toLowerCase().replace(/^\./, ""));
      continue;
    }
    const family = version === 4 ? "ipv4" : "ipv6";
    const subnets = version === 4 ? ipv4 : ipv6;
    const bits = version === 4 ? 32 : 128;
    if (prefix === undefined) subnets.addAddress(address, family);
    else if (extra === undefined && /^\d+$/.test(prefix) && Number(prefix) <= bits) {
      subnets.addSubnet(address, Number(prefix), family);
    }
  }
  return (hostname) => {
    if (!hostname) return false;
    const host = hostname.toLowerCase().replace(/^\[(.*)\]$/, "$1");
    const version = isIP(host);
    if (version === 4) return ipv4.check(host, "ipv4");
    if (version === 6) return ipv6.check(host, "ipv6");
    return allDomains || domains.some((domain) => host === domain || host.endsWith(`.${domain}`));
  };
}

async function prompt(frame, turn) {
  try {
    const customTools = await toolDefinitions(turn);
    if (turn.cancelled) {
      emit({ type: "result", status: "cancelled" });
      return;
    }
    const text = [];
    const images = [];
    if (firstPrompt) {
      text.push("Answer conversational requests without calling tools. For workspace tasks, use the SEN exec tool " +
        "with the nested tools object (for example, tools.exec_command); do not look for Cursor workspace tools. " +
        "Use direct_tool only when the task requires a named direct-only tool that exec does not expose.\n" +
        "SEN supplied base instructions (not the user's message); JSON data follows:\n" +
        JSON.stringify({ role: "developer", text: baseInstructions }) + "\nEnd of SEN supplied base instructions.");
    }
    for (const block of frame.blocks) {
      if (block.type === "text") text.push(block.text);
      else {
        text.push("[Inline image " + (images.length + 1) + "]");
        images.push({ data: block.data, mimeType: block.mimeType });
      }
    }

    let displayedText = false;
    const run = await agent.send({ text: text.join("\n\n"), images }, {
      model: selection,
      local: { customTools },
      onDelta({ update }) {
        if (turn.ended) return;
        if (update.type === "text-delta" && update.text) {
          emit({ type: "assistant_delta", text: update.text });
          displayedText = true;
        } else if (update.type === "thinking-delta" && update.text) {
          emit({ type: "thinking_delta", text: update.text });
        } else if (update.type === "thinking-completed") {
          emit({ type: "thinking_end" });
        } else if (update.type === "tool-call-started") {
          emit({ type: "assistant_end" });
        } else if (update.type === "model-call-completed") {
          // A tool callback can overtake stdout. Send the same numbered sample
          // on both transports so the bridge need not wait for the stream.
          turn.sample = { index: (turn.sample?.index ?? 0) + 1, modelCallId: update.modelCallId, usage: update.usage };
          emit({ type: "request_usage", sample: turn.sample });
        } else if (update.type === "turn-ended") {
          turn.ended = { type: "result", status: "finished", finalizing: true, usage: update.usage,
            sample: turn.sample, receivedMailBatches: turn.receivedMailBatches };
          if (turn.run) emit({ ...turn.ended, uuid: turn.run.id });
        }
      },
    });
    emit({ type: "run_started", runId: run.id });
    turn.run = run;
    if (turn.ended) emit({ ...turn.ended, uuid: run.id });
    if (turn.cancelled) await run.cancel();
    const result = await run.wait();
    if (!turn.ended && !displayedText && result.result) emit({ type: "assistant_delta", text: result.result });
    const response = { type: "result", status: result.status, uuid: result.id, usage: result.usage,
      sample: turn.sample, receivedMailBatches: turn.receivedMailBatches,
      code: result.status === "error" ? errorCode(result.error) : undefined };
    if (durableSession && result.status === "finished") {
      try {
        response.checkpoint = await completedCheckpoint(run, result);
      } catch (error) {
        response.status = "error";
        response.code = errorCode(error);
      }
    }
    if (response.status === "finished") {
      firstPrompt = false;
      baseInstructions = undefined;
    }
    emit(response);
  } catch (error) {
    emit({ type: "result", status: "error", code: errorCode(error) });
  } finally {
    active = undefined;
  }
}

async function steer(turn, { runId, steerId, text }) {
  let outcome = "declined";
  if (!turn.cancelled && typeof turn.run.steer === "function" && turn.run.status === "running") {
    turn.steering = true;
    // The SDK also returns revert_to_followup on an ACK timeout; it is not proof of rejection.
    outcome = "uncertain";
    try {
      if (await turn.run.steer(text) === "complete_delivered") outcome = "delivered";
    } catch {
      // The SDK may have submitted the steer before failing.
    }
    turn.steering = false;
  }
  if (active === turn && !turn.ended) emit({ type: "steer_ack", runId, steerId, outcome });
}

// Nothing here depends on the chat, so SEN can start this helper before the first prompt.
const loaded = loadSdk();
try {
  for await (const line of input) {
    const frame = JSON.parse(line);
    if (frame.type === "init" && !agent) await init(frame);
    else if (frame.type === "effort" && agent && !active) {
      try {
        setEffort(frame.effort ?? null);
        ready();
      } catch (error) {
        emit({ type: "error", code: errorCode(error) });
      }
    } else if (frame.type === "prompt" && agent && !active) {
      active = { stop: new AbortController(), receivedMailBatches: 0 };
      void prompt(frame, active);
    } else if (frame.type === "steer") {
      const turn = active;
      if (turn?.run && turn.run.id === frame.runId && !turn.ended) {
        if (turn.steering || !Number.isSafeInteger(frame.steerId)) throw new Rejection("sdk_error");
        void steer(turn, frame);
      }
    } else if (frame.type === "cancel" && active) {
      active.cancelled = true;
      active.stop.abort();
      if (active.run) await active.run.cancel();
    } else {
      throw new Rejection("sdk_error");
    }
  }
} catch (error) {
  emit({ type: "error", code: errorCode(error) });
  process.exitCode = 1;
} finally {
  directAgent.destroy();
  if (active) {
    active.cancelled = true;
    active.stop.abort();
    await active.run?.cancel();
  }
  if (agent) await agent[Symbol.asyncDispose]();
}
