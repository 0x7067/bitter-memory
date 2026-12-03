// Install in the OpenCode plugins directory with bm on PATH.
import { spawn } from "node:child_process";
import { basename } from "node:path";
import { createHash } from "node:crypto";

function bm(args, input = "") {
  return new Promise((resolve, reject) => {
    const proc = spawn("bm", args, { stdio: ["pipe", "pipe", "pipe"] });
    let output = "", error = "";
    proc.stdout.setEncoding("utf8").on("data", chunk => output += chunk);
    proc.stderr.setEncoding("utf8").on("data", chunk => error += chunk);
    proc.on("error", reject);
    proc.stdin.on("error", reject);
    proc.on("close", code => code === 0 ? resolve(output) : reject(new Error(error || "bm failed")));
    proc.stdin.end(input);
  });
}
export const BitterMemory = async ({ directory, client }) => {
  const contexts = new Map();
  const roles = new Map();
  return {
    "experimental.chat.system.transform": async ({ sessionID }, output) => {
      if (!sessionID) return;
      if (!contexts.has(sessionID)) contexts.set(sessionID, await bm(["l0", "--project", basename(directory)]));
      const context = contexts.get(sessionID);
      if (context) output.system.push("<bitter-memory-l0>\n" + context + "</bitter-memory-l0>");
    },
    event: async ({ event }) => {
      const p = event.properties;
      if (event.type === "session.deleted") {
        contexts.delete(p.info.id);
        roles.delete(p.info.id);
        return;
      }
      if (!["message.updated", "message.part.updated"].includes(event.type)) return;
      const record = p.info ?? p.part;
      const session = record.sessionID;
      if (!roles.has(session)) roles.set(session, new Map());
      const sessionRoles = roles.get(session);
      const id = record.messageID ?? record.id;
      if (record.role) sessionRoles.set(id, record.role);
      if (!sessionRoles.has(id) && record.messageID) {
        const response = await client.session.message({ path: { id: session, messageID: id } });
        if (response.data?.info?.role) sessionRoles.set(id, response.data.info.role);
      }
      const role = sessionRoles.get(id);
      const message = { role: "system", content: record };
      if (record.type === "text") Object.assign(message, { role, content: record.text });
      if (record.type === "tool") {
        const parts = [{ type: "tool_use", name: record.tool, input: record.state?.input }];
        if (record.state?.status === "completed" || record.state?.status === "error")
          parts.push({ type: "tool_result", content: record.state.output ?? record.state.error });
        Object.assign(message, { role: "assistant", content: parts });
      }
      const data = JSON.stringify({ message, original: record });
      const key = createHash("sha256").update(data).digest("hex");
      await bm(["ingest", "--session", session, "--agent", "opencode", "--cwd", directory,
        "--dedupe-key", key, "--transcript-record"], data);
    },
  };
};
