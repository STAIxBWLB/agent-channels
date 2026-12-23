import { expect, test } from "bun:test";
import { runInNewContext } from "node:vm";

// Execute the embedded handlers against a delayed, entirely local API double.
test("a late scan blocks collection and registration survives refresh", async () => {
  const html = await Bun.file(import.meta.dir + "/../src/panel.html").text();
  const elements = new Map();
  const element = () => ({
    children: [],
    append(child) { this.children.push(child); },
    replaceChildren() { this.children = []; },
    add() {}, setAttribute() {}, reportValidity() { return true; },
  });
  const byId = id => {
    if (!elements.has(id)) elements.set(id, element());
    return elements.get(id);
  };
  const requests = [];
  const delayed = Promise.withResolvers();
  const beta = { name: "Fixture B", slug: "beta", managed: false, priority: "low" };
  byId("token").value = "fixture-test";
  runInNewContext(html.split("<script>")[1].split("</script>")[0], {
    document: { createElement: element, getElementById: byId },
    Option: class {},
    async fetch(url, options) {
      const body = JSON.parse(options.body);
      requests.push({ url, auth: options.headers.Authorization, body });
      if (body.action === "once") return { ok: false, json: () => ({ error: "protected", advice: "Protected dialog. Wait for a clear scan." }) };
      if (body.action === "scan") await delayed.promise;
      if (body.action === "register") beta.managed = true;
      return { ok: true, json: () => ({
        revision: (beta.managed ? "b" : "a").repeat(64), health: {}, rooms: [beta],
        scanned: body.action === "scan" ? ["beta"] : undefined,
        registered: body.action === "register" ? "beta" : undefined,
      }) };
    },
  });
  await byId("refresh").onclick();
  const scan = byId("scan").onclick();
  await byId("once").onclick();
  expect(requests.length).toBe(2);
  delayed.resolve();
  await scan;
  await byId("rooms").children[0].children.at(-1).onclick();
  expect(requests[2]).toEqual({
    url: "/api", auth: "Bearer fixture-test",
    body: { action: "register", slug: "beta", revision: "a".repeat(64) },
  });
  await byId("run").onclick();
  expect(requests[3].body).toEqual({ action: "run", revision: "b".repeat(64) });
  expect(byId("registered").textContent).toBe("Registered beta");
  await byId("once").onclick();
  expect(byId("notice").textContent).toContain("Protected dialog. Wait for a clear scan.");
});
