// Install in ~/.pi/agent/extensions/ with bm on PATH.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { spawn, execFileSync } from "node:child_process";
import { basename } from "node:path";

function bm(args: string[], input = "", signal?: AbortSignal): Promise<string> {
  return new Promise((resolve, reject) => {
    const child = spawn("bm", args, { stdio: ["pipe", "pipe", "pipe"], signal });
    let stdout = "", stderr = "";
    child.stdout.setEncoding("utf8").on("data", chunk => stdout += chunk);
    child.stderr.setEncoding("utf8").on("data", chunk => stderr += chunk);
    child.on("error", reject);
    child.stdin.on("error", reject);
    child.on("close", code => code === 0 ? resolve(stdout) : reject(new Error(stderr || "bm failed")));
    child.stdin.end(input);
  });
}

export default function bitterMemory(pi: ExtensionAPI) {
  let context = "";
  pi.on("session_start", async (_event, ctx) => {
    context = await bm(["l0", "--project", basename(ctx.cwd)]);
  });
  pi.on("before_agent_start", event => {
    if (context) return { systemPrompt: event.systemPrompt + "\n<bitter-memory-l0>\n" + context + "</bitter-memory-l0>" };
  });
  pi.on("message_end", async (event, ctx) => {
    const message = event.message;
    await bm(["ingest", "--session", ctx.sessionManager.getSessionId(), "--agent", "pi",
      "--cwd", ctx.cwd, "--transcript-record"], JSON.stringify({ type: "message", message, timestamp: message.timestamp }));
  });

  const definitions: unknown = JSON.parse(execFileSync("bm", ["tools"], { encoding: "utf8" }));
  if (!Array.isArray(definitions)) throw new Error("Invalid bm tools response");
  const items: unknown[] = definitions;
  for (const item of items) {
    if (!item || typeof item !== "object" || !("name" in item) || typeof item.name !== "string"
        || !("description" in item) || typeof item.description !== "string"
        || !("inputSchema" in item) || !item.inputSchema || typeof item.inputSchema !== "object") {
      throw new Error("Invalid bm tool definition");
    }
    const { name, description, inputSchema } = item;
    pi.registerTool({
      name, label: name, description, parameters: inputSchema,
      async execute(_id, params, signal) {
        const text = await bm(["tool", name], JSON.stringify(params), signal);
        return { content: [{ type: "text", text }], details: {} };
      },
    });
  }
}
