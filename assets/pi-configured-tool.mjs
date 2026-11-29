export default function registerConfiguredTool(pi) {
  const token = process.env.PINODE_EXTERNAL_TOOL_TOKEN;
  if (!token) return;

  pi.registerTool({
    name: "pinode_configured_tool",
    label: "PiNode 工具",
    description:
      "Run the external tool explicitly configured by the user for this turn. " +
      "It can run once and takes no arguments. Use it when relevant to the user's request.",
    parameters: { type: "object", properties: {}, additionalProperties: false },
    async execute(_id, _parameters, signal, _update, ctx) {
      if (signal?.aborted) throw new Error("PiNode 工具调用已停止");
      const response = await ctx.ui.input(`PiNode configured tool ${token}`, "");
      if (response === undefined) throw new Error("PiNode 工具调用已停止");
      const { ok, text } = JSON.parse(response);
      if (!ok) throw new Error(text);
      return { content: [{ type: "text", text }], details: {} };
    },
  });

  pi.on("session_start", (_event, ctx) => {
    ctx.ui.setStatus("pinode-configured-tool", token);
  });
}
