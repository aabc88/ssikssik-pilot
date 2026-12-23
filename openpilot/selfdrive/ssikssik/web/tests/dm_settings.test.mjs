import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const api = await readFile(new URL("../js/shared/api.js", import.meta.url), "utf8");
const runtime = await readFile(new URL("../js/realtime/app_realtime.js", import.meta.url), "utf8");

test("experimental DM requires acknowledgement before a settings write", async () => {
  const writes = [];
  let accepted = false;
  let prompts = 0;
  const context = vm.createContext({
    window: { SsikssikParamCommit: { create: () => ({ commit: async (...args) => writes.push(args) }) } },
    appConfirm: async () => { prompts++; return accepted; },
    getUIText: (_key, fallback) => fallback,
  });
  vm.runInContext(api, context);
  await assert.rejects(context.setParam("DriverMonitoringMode", 1));
  assert.equal(writes.length, 0);
  accepted = true;
  await context.setParam("DriverMonitoringMode", "1");
  assert.equal(writes.length, 1);
  assert.equal(prompts, 2);
  await context.setParam("DriverMonitoringMode", 0);
  await context.setParam("SsikssikVisionEnabled", 1);
  assert.equal(prompts, 2);
  assert.equal(writes.length, 3);
});

test("ssikssik Vision accepts typed booleans from Params and raw legacy values", () => {
  const start = runtime.indexOf("function normalizeRuntimeBool(");
  const end = runtime.indexOf("let _ssikssikVisionEnvironmentSignature", start);
  const context = vm.createContext({ SSIKSSIK_DEVICE_RUNTIME_STATE: {}, window: {} });
  vm.runInContext(runtime.slice(start, end), context);
  for (const value of [true, 1, "1", "true"]) {
    context.updateSsikssikDeviceRuntimeState({ carrotVisionEnabled: value });
    assert.equal(context.SSIKSSIK_DEVICE_RUNTIME_STATE.carrotVisionEnabled, 1);
  }
  for (const value of [false, 0, "0", "false"]) {
    context.updateSsikssikDeviceRuntimeState({ carrotVisionEnabled: value });
    assert.equal(context.SSIKSSIK_DEVICE_RUNTIME_STATE.carrotVisionEnabled, 0);
  }
});
