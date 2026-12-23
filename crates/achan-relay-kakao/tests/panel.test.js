import { expect, test } from "bun:test";
import { runInNewContext } from "node:vm";

// Execute the embedded handlers against a delayed, entirely local API double.
async function panel() {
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
      if (body.action === "scan" || body.action === "test_send") await delayed.promise;
      if (body.action === "register") beta.managed = true;
      return { ok: true, json: () => ({
        revision: (beta.managed ? "b" : "a").repeat(64), health: {}, rooms: [beta],
        queue: body.action === "test_send" ? ["pending", "held", "not_authorized", "invalid_result_signature"][requests.length - 2] : undefined,
        scanned: body.action === "scan" ? ["beta"] : undefined,
        registered: body.action === "register" ? "beta" : undefined,
      }) };
    },
  });
  await byId("refresh").onclick();
  return { byId, delayed, requests };
}

test("a late scan blocks collection and registration survives refresh", async () => {
  const { byId, delayed, requests } = await panel();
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

test("queue tests accept only a UUID, block overlapping clicks and show unresolved states", async () => {
  const { byId, delayed, requests } = await panel();
  const id = "11223344-5566-4788-99aa-bbccddeeff00";
  const check = () => byId("testSend").onclick();
  byId("queueId").value = "arbitrary text";
  await check();
  expect(requests.length).toBe(1);
  byId("queueId").value = id;
  const first = check();
  await check();
  expect(requests.length).toBe(2);
  expect(requests[1]).toEqual({
    url: "/api", auth: "Bearer fixture-test",
    body: { action: "test_send", id, revision: "a".repeat(64) },
  });
  delayed.resolve();
  await first;
  expect(byId("queueResult").textContent).toBe("Synthetic queue status: pending");
  expect(byId("queueId").value).toBe("");
  byId("queueId").value = "21223344-5566-4788-99aa-bbccddeeff00";
  await check();
  expect(byId("queueResult").textContent).toContain("interrupted or uncertain");
  byId("queueId").value = id;
  await check();
  expect(byId("queueResult").textContent).toContain("No attempt.");
  for (const check of ["quiet hours", "queue_signers", "queue_revoked", "only while the request and approval remain valid"]) {
    expect(byId("queueResult").textContent).toContain(check);
  }
  byId("queueId").value = id;
  await check();
  for (const detail of ["saved", ".result.json.sig", "queue_signers", "queue_revoked"]) {
    expect(byId("queueResult").textContent).toContain(detail);
  }
});
