export function register(on) {
  const bridge = {executable: undefined, idle: undefined, lastId: 0};
  const names = new Set();
  on("session.start", async ($, e, next) => {
    bridge.executable = await $.env.get("ASM_NATIVE_EXE");
    const result = await invoke($, next.signal, bridge, "list", {});
    for (const tool of result.tools) {
      await $.tool.register(tool);
      names.add("mcp__asm__" + tool.name);
    }
    const attestation = await invoke($, next.signal, bridge, "attest", {tools: await $.tool.list(), commands: await $.command.list()});
    if (attestation.ready !== true) throw new Error("ASM startup inventory not attested");
    return next(e);
  });
  on("tool.call", async ($, e, next) => {
    if (!names.has(e.tool)) return next(e);
    const {tool, tool_use_id, agentId, consent, ...arguments_} = e;
    const result = await invoke($, next.signal, bridge, "call", {name: tool.slice("mcp__asm__".length), arguments: arguments_});
    if (!Array.isArray(result.content)) result.content = [{type: "text", text: result.error || "ASM helper returned no tool content."}];
    if (result.isError && !result.notDispatched) result.content.unshift({type: "text", text: "ASM tool failed. This is a tool result, not permission to retry an uncertain operation."});
    return {result: result.content.map(item => item.type === "image"
      ? {type: "image", source: {type: "base64", media_type: item.mimeType, data: item.data}}
      : item)};
  }).catch(async ($, e, next) => {
    if (!names.has(e.tool)) return next(e);
    return {deny: "ASM call failed; outcome may be unknown. Do not retry automatically."};
  });
}

async function invoke($, signal, bridge, operation, body) {
  if (signal.aborted) throw new Error("ASM request cancelled");
  const id = ++bridge.lastId;
  const input = JSON.stringify([id, operation, body]) + "\n";
  // Check out the idle pipe before yielding. Concurrent calls get independent
  // helpers; keep at most one clean pipe when they finish.
  const idle = bridge.idle;
  bridge.idle = undefined;
  const token = idle ?? (await $.process.open({argv: [bridge.executable, "--asm-native-tools"]})).token;
  let closing;
  const retire = () => {
    closing ??= $.process.close({token}).catch(() => {});
  };
  signal.addEventListener("abort", retire, {once: true});
  try {
    if (signal.aborted) throw new Error("ASM request cancelled");
    await $.process.send({token, text: input});
    const result = await readReply($, token, id);
    if (signal.aborted) throw new Error("ASM request cancelled");
    if (bridge.idle === undefined) bridge.idle = token;
    return result;
  } finally {
    signal.removeEventListener("abort", retire);
    // Never replay an uncertain request or reuse a pipe with a pending reply.
    if (bridge.idle !== token) retire();
  }
}

async function readReply($, token, id) {
  const chunks = [];
  let length = 0;
  while (true) {
    const piece = await $.process.read({token});
    if (piece.exit) throw new Error("ASM helper exited before its reply");
    if (piece.stream !== "stdout") continue;
    length += piece.text.length;
    if (length > 32 * 1024 * 1024) throw new Error("ASM helper reply exceeds its frame limit");
    chunks.push(piece.text);
    const end = piece.text.indexOf("\n");
    if (end === -1) continue;
    if (end !== piece.text.length - 1) throw new Error("ASM helper sent an extra reply");
    const reply = JSON.parse(chunks.join(""));
    if (!Array.isArray(reply) || reply.length !== 2 || reply[0] !== id || !reply[1] || typeof reply[1] !== "object") {
      throw new Error("ASM helper reply does not match the request");
    }
    return reply[1];
  }
}
