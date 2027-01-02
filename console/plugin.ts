import { execFile } from "node:child_process";
import { lstat, realpath } from "node:fs/promises";
import { isAbsolute } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import type { ConsoleHost, ConsolePlugin, ConsoleProvider } from "@staix/agent-console/contract";

const run = promisify(execFile);
const binary = fileURLToPath(new URL("../achan", import.meta.url));

interface Channel {
  channel: string;
  pending: number;
  receipts: number;
  cursors: number;
  last_run_at: string | null;
}

const unmoved = async (root: string) => await realpath(root) === root && (await lstat(root)).isDirectory();

// Keep the browser module self-contained. The host supplies snapshots and
// renders table cells as text. No timer or action port is needed.
function panel({ mount, ui, onSnapshot }: ConsoleHost) {
  onSnapshot(({ channels, error }) => {
    if (!Array.isArray(channels)) {
      const hint = error === "workspace"
        ? "Name an absolute workspace directory in console/workspaces/achan.json (Agent Console 0.4.5 or later) or in ACHAN_WORKSPACE. If your Agent Suite version registers this panel, set [tools.achan] workspace instead, preview with asuite sync --tools achan and repeat it with --apply. Then restart the console."
        : "Check the installed package and run achan doctor in the configured workspace.";
      mount.replaceChildren(ui.empty("Channel status unavailable", hint));
      return;
    }
    mount.replaceChildren(ui.table({
      caption: "Channel status",
      columns: [
        { key: "channel", label: "Channel" },
        { key: "pending", label: "Pending", format: "number", align: "end" },
        { key: "receipts", label: "Receipts", format: "number", align: "end" },
        { key: "cursors", label: "Cursors", format: "number", align: "end" },
        { key: "last_run_at", label: "Last cursor (UTC)" },
      ],
      rows: channels.map((row: Channel) => ({
        ...row, last_run_at: row.last_run_at ?? "No timestamp",
      })),
    }));
  });
  return { show() {}, hide() {}, destroy() { mount.replaceChildren(); } };
}

export default {
  manifest: {
    api: 1,
    tool: "achan",
    version: "0.1.12",
    title: "Channels",
    panels: [{ id: "status", title: "Status" }],
  },

  async open({ workspace }): Promise<ConsoleProvider> {
    // Consoles older than 0.4.5 pass no workspace.
    const configured = process.env.ACHAN_WORKSPACE;
    const root = workspace ?? (configured && isAbsolute(configured)
      ? await realpath(configured).catch(() => undefined)
      : undefined);
    return {
      assets: { js: `export default ${panel.toString()};` },
      async snapshot({ panel }) {
        if (panel !== "status") return {};
        if (!root) return { error: "workspace" };
        try {
          if (!await unmoved(root).catch(() => false)) return { error: "workspace" };
          if (!(await lstat(binary)).isFile()) return { error: "status" };
          const { stdout } = await run(binary, ["--workspace", root, "status", "--channels", "--json"], {
            timeout: 4000, maxBuffer: 1024 * 1024, encoding: "utf8",
          });
          const result = JSON.parse(stdout);
          if (result.ok === true && Array.isArray(result.channels)) {
            const channels = result.channels.map(({ channel, pending, receipts, cursors, last_run_at }: Channel) =>
              ({ channel, pending, receipts, cursors, last_run_at }));
            return { channels };
          }
        } catch {
          // Child process errors can include arguments, stderr and paths.
        }
        return { error: "status" };
      },
      async action() {
        return { ok: false, error: "Channels is read-only. Use the status panel to view counts." };
      },
    };
  },
} satisfies ConsolePlugin;
