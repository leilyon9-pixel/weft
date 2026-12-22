// Google keeps the OAuth credentials. The CLI proposes one action in an empty
// directory; Pi validates and executes it through the same hooks as other models.
import { pathToFileURL } from "node:url";
import { realpathSync } from "node:fs";
import { dirname, resolve } from "node:path";

// Extensions live in run directories, outside Pi's node_modules tree.
const piAi = resolve(dirname(realpathSync(process.argv[1])), "../../../pi-ai/dist/index.js");
const { createAssistantMessageEventStream, createProvider, getCurrentTools } = await import(pathToFileURL(piAi).href);
import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";

const settings = {
  modelProvider: "",
  useG1Credits: false,
  allowNonWorkspaceAccess: false,
  permissions: { deny: ["command(*)", "read_file(*)", "write_file(*)", "read_url(*)", "execute_url(*)", "mcp(*)"] },
};

// The login directories are the ones Weft inherited: the workflow's env, which
// this process carries for its commands, must not move the client's login.
function clientEnv(loginDirs) {
  const fold = (name) => (process.platform === "win32" ? name.toUpperCase() : name);
  const moved = new Set(Object.keys(loginDirs).map(fold));
  const kept = Object.entries(process.env).filter(([name]) => !moved.has(fold(name)));
  const inherited = Object.entries(loginDirs).filter(([, value]) => value !== null);
  return Object.fromEntries([...kept, ...inherited]);
}

async function request(client, env, model, context, options) {
  if (options.apiKey) throw new Error("拒绝使用外部凭据调用 Gemini");
  const names = getCurrentTools(context.messages).map((tool) => tool.name);
  const schema = {
    type: "object",
    properties: {
      tool: { type: "string", enum: names },
      arguments: { type: "string", description: "JSON-encoded object of tool arguments" },
    },
    required: ["tool", "arguments"],
  };
  const instructions = "Choose exactly one next tool call from the transcript. Use only the listed tools. " +
    "Never run tools yourself. Return tool and arguments (JSON string). " +
    (names.includes("reply") ? "Finish with reply or the relevant proposal tool.\n" : "Finish with deliver.\n");
  const content = instructions + JSON.stringify(context.messages);
  const args = [
    "--model", model.id, "--settings", JSON.stringify(settings), "--disable-slash-commands",
    "--input-format", "stream-json", "--output-format", "stream-json", "--json-schema", JSON.stringify(schema),
  ];
  const cwd = await mkdtemp(join(tmpdir(), "weft-gemini-"));
  try {
    const payload = { event: "user", message: { content } };
    const data = await options.onPayload?.(payload, model) ?? payload;
    const stdout = await new Promise((resolve, reject) => {
      const script = client.endsWith(".mjs");
      const child = execFile(script ? process.execPath : client, script ? [client, ...args] : args,
        { cwd, env, windowsHide: true, signal: options.signal, maxBuffer: 16 * 1024 * 1024 },
        (err, out) => err ? reject(new Error("Gemini 调用失败，请检查 Google OAuth、模型和额度")) : resolve(out));
      child.stdin.on("error", () => reject(new Error("Gemini 输入通道已关闭")));
      child.stdin.end(JSON.stringify(data) + "\n");
    });
    const events = stdout.trim().split(/\r?\n/).map((line) => JSON.parse(line));
    for (const event of events) await options.onProviderStreamEvent?.(event, model);
    const result = events.find((e) => e.event === "result")?.result;
    if (result?.status !== "SUCCESS") throw new Error("Gemini 未完成请求");
    const action = result.structured_output ?? JSON.parse(result.response);
    if (!names.includes(action.tool)) throw new Error("Gemini 请求了未授权工具");
    return { action, usage: result.usage ?? {} };
  } finally {
    await rm(cwd, { recursive: true, force: true });
  }
}

export function registerGemini(pi, id, client, loginDirs) {
  const env = clientEnv(loginDirs);
  const provider = "weft-gemini";
  const api = "weft-agy";
  const cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
  function stream(model, context, options = {}) {
    const events = createAssistantMessageEventStream();
    const msg = {
      role: "assistant", content: [], api, provider, model: id, timestamp: Date.now(), stopReason: "pending",
      usage: { ...cost, totalTokens: 0, cost: { ...cost, total: 0 } },
    };
    events.push({ type: "start", partial: msg });
    request(client, env, model, context, options).then(({ action, usage }) => {
      const args = JSON.parse(action.arguments);
      const call = { type: "toolCall", id: randomUUID(), name: action.tool, arguments: args };
      Object.assign(msg.usage, {
        input: usage.input_tokens ?? 0,
        output: usage.output_tokens ?? 0, cacheRead: usage.cache_read_tokens ?? 0,
        totalTokens: usage.total_tokens ?? 0,
      });
      msg.content.push(call);
      events.push({ type: "toolcall_start", contentIndex: 0, partial: msg });
      events.push({ type: "toolcall_delta", contentIndex: 0, delta: action.arguments, partial: msg });
      events.push({ type: "toolcall_end", contentIndex: 0, toolCall: call, partial: msg });
      msg.stopReason = "toolUse";
      events.push({ type: "done", reason: msg.stopReason, message: msg });
    }).catch((error) => {
      msg.stopReason = options.signal?.aborted ? "aborted" : "error";
      msg.errorMessage = error.message;
      events.push({ type: "error", reason: msg.stopReason, error: msg });
    }).finally(() => events.end());
    return events;
  }
  pi.registerProvider(createProvider({
    id: provider, name: "Gemini · Google OAuth", baseUrl: "local://antigravity",
    // Pi calls its ambient-auth interface apiKey. Never accept or return a key.
    // The Rust adapter already verified the CLI's Google OAuth session.
    auth: { apiKey: {
      name: "Google OAuth",
      check: async () => ({ type: "oauth", source: "Google OAuth" }),
      resolve: async ({ credential }) => credential ? undefined : { auth: {}, source: "Google OAuth" },
    } },
    models: [{ id, name: id, provider, api, baseUrl: "local://antigravity", reasoning: false,
      input: ["text"], cost, contextWindow: 128000, maxTokens: 8192 }],
    api: { stream, streamSimple: stream },
  }));
}
