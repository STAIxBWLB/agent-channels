import { expect, test } from "bun:test";
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, realpathSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

// Set ACHAN_PACKAGE to an unpacked release archive to test its two files.
const packaged = process.env.ACHAN_PACKAGE;
const shipped = {
  binary: packaged ? join(packaged, "achan") : resolve(process.env.CARGO_TARGET_DIR ?? "target", "debug/achan"),
  plugin: packaged ? join(packaged, "console/plugin.ts") : "console/plugin.ts",
};

test("the packaged status panel renders safe snapshots from the launch workspace only", async () => {
  const dir = mkdtempSync(join(tmpdir(), "achan-panel-"));
  const original = process.env.ACHAN_WORKSPACE;
  try {
    const binary = join(dir, "achan");
    const root = join(dir, "synthetic workspace");
    mkdirSync(root);
    copyFileSync("tests/fixtures/workspace.config.yaml", join(root, "workspace.config.yaml"));
    copyFileSync(shipped.binary, binary);
    const run = (...args: string[]) =>
      JSON.parse(execFileSync(binary, [...args, "--json"], { cwd: root, encoding: "utf8" }));
    const manifest = run("manifest");
    const module = join(dir, manifest.consolePlugin.path);
    mkdirSync(join(dir, "console"));
    copyFileSync(shipped.plugin, module);
    const plugin = (await import(module)).default;
    expect(plugin.manifest).toEqual({
      api: manifest.consolePlugin.api, tool: manifest.name, version: manifest.version,
      title: "Channels", panels: [{ id: "status", title: "Status" }],
    });

    const context = { home: dir, log() { throw new Error("unexpected log"); } };
    const request = { panel: "status", after: 0, workspace: dir, path: "ignored" };
    process.env.ACHAN_WORKSPACE = ".";
    expect(await (await plugin.open(context)).snapshot(request)).toEqual({ error: "workspace" });
    process.env.ACHAN_WORKSPACE = root;
    const provider = await plugin.open(context);
    process.env.ACHAN_WORKSPACE = dir;
    expect(await provider.snapshot({ panel: "inbox", after: 0 })).toEqual({});
    expect((await provider.action({ action: "send" })).ok).toBe(false);
    expect((await provider.snapshot(request)).channels[1].pending).toBe(0);

    writeFileSync(join(root, "private.txt"), "SYNTHETIC_BODY");
    expect(run("drop", "import", "private.txt", "--channel", "incoming").outcome).toBe("imported");
    const log = join(root, "inbox/_state/sync-cursors.jsonl");
    writeFileSync(log, JSON.stringify({
      schema: "sync-cursor/v1", channel: "cloud", last_run_at: "2026-01-02T00:00:00Z",
      account: "SYNTHETIC_SECRET",
    }));
    const data = await provider.snapshot(request);
    expect(data).toEqual({ channels: [
      { channel: "cloud", pending: 0, receipts: 0, cursors: 1, last_run_at: "2026-01-02T00:00:00Z" },
      { channel: "incoming", pending: 1, receipts: 1, cursors: 0, last_run_at: null },
    ] });

    // Evaluate the actual browser module with the three host methods it uses.
    const source = Buffer.from(provider.assets.js).toString("base64");
    const render = (await import("data:text/javascript;base64," + source)).default;
    let view: any;
    let publish!: (snapshot: unknown) => void;
    const panel = render({
      mount: { replaceChildren(value: unknown) { view = value; } },
      ui: { table: (value: unknown) => value, empty: (title: string, hint: string) => ({ title, hint }) },
      onSnapshot(callback: typeof publish) { publish = callback; },
    });
    panel.show("status");
    publish(data);
    expect(view.rows).toEqual([data.channels[0], { ...data.channels[1], last_run_at: "No timestamp" }]);
    expect(view.columns.map((column: { key: string }) => column.key))
      .toEqual(["channel", "pending", "receipts", "cursors", "last_run_at"]);
    writeFileSync(log, "SYNTHETIC_SECRET");
    const failed = await provider.snapshot(request);
    expect(failed).toEqual({ error: "status" });
    publish({ error: "workspace" });
    for (const step of ["console/workspaces/achan.json (Agent Console 0.4.5 or later)", "ACHAN_WORKSPACE", "[tools.achan] workspace",
      "asuite sync --tools achan", "restart the console"]) expect(view.hint).toContain(step);
    publish(failed);
    expect(view.hint).toContain("achan doctor");
    expect(view.rows).toBeUndefined();
    panel.hide();
    panel.destroy();
    expect(view).toBeUndefined();
    rmSync(binary);
    expect(await provider.snapshot(request)).toEqual({ error: "status" });
  } finally {
    if (original === undefined) delete process.env.ACHAN_WORKSPACE;
    else process.env.ACHAN_WORKSPACE = original;
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the panel reads the workspace that the console passes", async () => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "achan-panel-")));
  const original = process.env.ACHAN_WORKSPACE;
  try {
    const binary = join(dir, "achan");
    mkdirSync(join(dir, "console"));
    copyFileSync(shipped.binary, binary);
    copyFileSync(shipped.plugin, join(dir, "console/plugin.ts"));
    const plugin = (await import(join(dir, "console/plugin.ts"))).default;
    // The two workspaces differ in the number of pending items.
    const [passed, exported] = ["passed", "exported"].map((name) => {
      const root = join(dir, name);
      mkdirSync(root);
      copyFileSync("tests/fixtures/workspace.config.yaml", join(root, "workspace.config.yaml"));
      return root;
    });
    writeFileSync(join(passed, "private.txt"), "SYNTHETIC_BODY");
    execFileSync(binary, ["drop", "import", "private.txt", "--channel", "incoming"], { cwd: passed });
    const open = (workspace?: string) =>
      plugin.open({ home: dir, log() { throw new Error("unexpected log"); }, ...(workspace && { workspace }) });
    const request = { panel: "status", after: 0 };
    const pending = async (provider: any) => {
      const shown = await provider.snapshot(request);
      expect(JSON.stringify(shown) + provider.assets.js).not.toContain(dir);
      return shown.channels?.[1].pending ?? shown;
    };

    // A binary that leaves a mark shows whether it ran.
    const mark = `${binary}.ran`;
    const watched = async (check: () => Promise<void>) => {
      rmSync(binary);
      writeFileSync(binary, '#!/bin/sh\n: > "$0.ran"\n', { mode: 0o755 });
      await check();
      expect(existsSync(mark)).toBe(false);
      rmSync(binary);
      copyFileSync(shipped.binary, binary);
    };

    delete process.env.ACHAN_WORKSPACE;
    await watched(async () => expect(await pending(await open())).toEqual({ error: "workspace" }));
    expect(await pending(await open(passed))).toBe(1);
    process.env.ACHAN_WORKSPACE = exported;
    expect(await pending(await open(passed))).toBe(1);
    expect(await pending(await open())).toBe(0);

    // Neither may read a directory that is gone or is something else now.
    for (const provider of [await open(passed), await open()]) {
      const root = await pending(provider) === 1 ? passed : exported;
      const away = `${root}-away`;
      await watched(async () => {
        renameSync(root, away);
        expect(await pending(provider)).toEqual({ error: "workspace" });
        writeFileSync(root, "");
        expect(await pending(provider)).toEqual({ error: "workspace" });
        rmSync(root);
        symlinkSync(away, root);
        expect(await pending(provider)).toEqual({ error: "workspace" });
      });
    }
    // A passed directory that is gone does not bring the other one back.
    process.env.ACHAN_WORKSPACE = `${exported}-away`;
    expect(await pending(await open(join(dir, "none")))).toEqual({ error: "workspace" });
  } finally {
    if (original === undefined) delete process.env.ACHAN_WORKSPACE;
    else process.env.ACHAN_WORKSPACE = original;
    rmSync(dir, { recursive: true, force: true });
  }
});
