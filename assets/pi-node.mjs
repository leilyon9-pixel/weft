// Loaded into Pi for every agent node. It limits what the agent can touch,
// runs the commands the node may use and takes delivery of its outputs.
// src/flow/agent.rs writes the configuration and reads the events.
import { readFileSync, realpathSync, writeFileSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve } from "node:path";

const OUTPUT_LIMIT = 20000;

// Resolves links in the existing part of a path, so a new file is judged by
// the directory it would really land in.
function real(path) {
  try {
    return realpathSync(path);
  } catch {
    const parent = dirname(path);
    return parent === path ? path : join(real(parent), basename(path));
  }
}

function within(path, root) {
  const rest = relative(real(root), path);
  return rest.split(/[\\/]/)[0] !== ".." && !isAbsolute(rest);
}

// Anthropic reports on each response which allowance paid for it.
function usesExtra(headers) {
  const value = (name) => headers[`anthropic-ratelimit-unified-${name}`] ?? "";
  return (
    value("overage-in-use") === "true" ||
    value("representative-claim") === "overage" ||
    (value("status") === "rejected" && value("overage-status").startsWith("allowed"))
  );
}

export default async function (pi) {
  const config = JSON.parse(readFileSync(process.env.PINODE_NODE_CONFIG, "utf8"));
  const deny = (text) => ({ block: true, reason: `PINODE_DENIED ${text}` });

  const { provider, model, client } = config.adapter;
  if (provider === "pinode-gemini") {
    const { registerGemini } = await import("./gemini.mjs");
    registerGemini(pi, model, client);
  }

  // Check the actual resolved model inside the process, including resumed runs.
  pi.on("session_start", (_event, ctx) => {
    if (ctx.model?.provider !== provider || ctx.model.id !== model) return;
    if (provider === "local") {
      if (!/^http:\/\/127\.0\.0\.1:\d+\/?$/.test(ctx.model.baseUrl)) return;
    } else if (provider === "pinode-gemini") {
      if (ctx.model.api !== "pinode-agy") return;
    } else if (!ctx.modelRegistry.isUsingOAuth(ctx.model)) {
      return;
    }
    ctx.ui.setStatus("pinode", "ready");
  });

  pi.on("after_provider_response", (event, ctx) => {
    if (config.allow_extra_usage || !usesExtra(event.headers)) return;
    ctx.ui.setStatus("pinode", "extra_usage");
    ctx.abort();
  });

  const chat = config.tools.includes("reply");
  pi.on("tool_call", (event, ctx) => {
    if (!config.tools.includes(event.toolName)) return deny(`未授权的工具 ${event.toolName}`);
    if (chat && !["ls", "read"].includes(event.toolName)) return;
    if (typeof event.input.path !== "string") return;
    // Pi expands shorthands such as ~ itself. Handing it the path that was
    // checked keeps both sides on the same file.
    const path = resolve(ctx.cwd, event.input.path);
    const target = real(path);
    const writes = event.toolName === "edit" || event.toolName === "write";
    const inProduct = within(target, ctx.cwd);
    if (chat && (!inProduct || relative(real(ctx.cwd), target).split(/[\\/]/).some((part) => part.toLowerCase() === ".git"))) {
      return deny("对话只允许读取仓库内的普通项目文件");
    }
    if (!inProduct && (writes || !config.readable.some((root) => within(target, root)))) {
      return deny(`${event.toolName} 越出产品目录 ${event.input.path}`);
    }
    if (writes && relative(real(ctx.cwd), target).split(/[\\/]/).some((part) => part.toLowerCase() === ".git")) {
      return deny(`不能修改 Git 数据 ${event.input.path}`);
    }
    event.input.path = path;
  });

  if (chat) {
    // A proposal terminates the turn but has no side effects. Rust validates
    // the full graph and records it for a separate user decision.
    for (const name of ["reply", "propose_node", "propose_workflow"]) {
      if (!config.tools.includes(name)) continue;
      const reply = name === "reply";
      pi.registerTool({
        name, label: name,
        description: reply ? "回答或追问，不修改工作流。" :
          name === "propose_node" ? "提出当前节点的修改，只提供要改的字段，等待用户确认。" :
            "提出完整的工作流及各节点 Markdown 正文，等待用户确认。",
        parameters: reply ? {
          type: "object", properties: { text: { type: "string" } },
          required: ["text"], additionalProperties: false,
        } : config.schema,
        executionMode: "sequential",
        async execute(_id, params) {
          return { content: [{ type: "text", text: "已提交给用户" }], details: params, terminate: true };
        },
      });
    }
    return;
  }

  if (config.tools.includes("run_command")) {
    let runs = 0;
    pi.registerTool({
      name: "run_command",
      label: "run_command",
      description: "在产品目录运行一条预先定义的命令，返回退出码和输出。",
      parameters: {
        type: "object",
        properties: { name: { type: "string", enum: Object.keys(config.commands) } },
        required: ["name"],
        additionalProperties: false,
      },
      async execute(_id, { name }, signal, _update, ctx) {
        const [program, ...args] = config.commands[name];
        const result = await pi.exec(program, args, { cwd: ctx.cwd, signal });
        const output = result.stdout + result.stderr;
        const log = join(config.logs, `${++runs}-${name}.txt`);
        writeFileSync(log, output);
        const shown =
          output.length > OUTPUT_LIMIT ? `（只显示结尾，完整输出在 ${log}）\n${output.slice(-OUTPUT_LIMIT)}` : output;
        return {
          content: [{ type: "text", text: `退出码 ${result.code}\n${shown}` }],
          details: { code: result.code },
          isError: result.code !== 0,
        };
      },
    });
  }

  // The engine starts the worker and answers the dialog with its result.
  if (config.dispatch) {
    pi.registerTool({
      name: "dispatch",
      label: "dispatch",
      description:
        "把一件定好内容的具体活交给工人，返回他的结果。工人看不到你的上下文，task 要写全目标、文件和完成标准。一次只能派一件。",
      parameters: {
        type: "object",
        properties: {
          task: { type: "string", description: "交给工人的完整说明" },
          writes: { type: "boolean", description: "工人是否可以修改文件，默认不可以" },
          commands: {
            type: "array",
            items: { type: "string", enum: Object.keys(config.commands) },
            description: "工人可以运行的命令，默认没有",
          },
        },
        required: ["task"],
        additionalProperties: false,
      },
      executionMode: "sequential",
      async execute(_id, params, _signal, _update, ctx) {
        const reply = await ctx.ui.editor("pinode-dispatch", JSON.stringify(params));
        if (reply === undefined) {
          return { content: [{ type: "text", text: "派活被取消" }], details: {}, isError: true };
        }
        const { ok, text } = JSON.parse(reply);
        return { content: [{ type: "text", text }], details: {}, isError: !ok };
      },
    });
  }

  let delivered = false;
  let reminded = false;
  pi.registerTool({
    name: "deliver",
    label: "deliver",
    description: "交出本节点的全部产出。工作完成后调用一次。",
    parameters: config.schema,
    async execute(_id, outputs) {
      delivered = true;
      return { content: [{ type: "text", text: "已交付" }], details: outputs, terminate: true };
    },
  });

  let failed = false;
  pi.on("message_end", (event) => {
    if (event.message.role === "assistant") failed = event.message.stopReason === "error";
  });
  pi.on("agent_before_settle", (event) => {
    if (delivered || reminded || failed) return;
    reminded = true;
    const content = "还没有交付。现在调用 deliver 交出全部产出。";
    return {
      entries: [...event.entries, { type: "custom_message", customType: "pinode", content, display: false }],
      continue: true,
    };
  });
}
