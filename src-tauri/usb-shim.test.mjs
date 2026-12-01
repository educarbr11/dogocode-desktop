// Auto-teste do shim com `invoke` falso: node --test src-tauri/usb-shim.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

function load({ devices, store = {} }) {
  const calls = [];
  let tick;
  let reads = 0;
  const invoke = async (cmd, args) => {
    calls.push(cmd);
    if (cmd === "usb_list") return devices.map((d) => ({ ...d }));
    if (cmd === "usb_open") return [{ interfaceNumber: 4, alternates: [{ endpoints: [{ endpointNumber: 1, direction: "in", type: "bulk", packetSize: 64 }] }] }];
    if (cmd === "usb_transfer_in") return ++reads < 3 ? null : [1, 2, 3]; // 2 fatias vazias, depois dados
    if (cmd === "usb_transfer_out") return args.data.length;
    return undefined;
  };
  const navigator = {};
  const sandbox = {
    navigator, EventTarget, Event, DOMException, Uint8Array, DataView, ArrayBuffer, Array, JSON, Set, Map, Object,
    window: { __TAURI__: { core: { invoke } } },
    localStorage: { getItem: (k) => store[k] ?? null, setItem: (k, v) => { store[k] = v; } },
    setInterval: (fn) => { tick = fn; },
  };
  vm.runInNewContext(readFileSync(new URL("./usb-shim.js", import.meta.url), "utf8"), sandbox);
  return { usb: navigator.usb, calls, tick: () => tick(), store };
}

const mb = { id: "1-2:7", vendorId: 0x0d28, productId: 0x0204, serialNumber: "ABC", productName: "micro:bit" };
const filters = [{ vendorId: 0x0d28, productId: 0x0204 }];

test("não instala se o navegador já tem WebUSB", () => {
  const nav = { usb: "nativo" };
  vm.runInNewContext(readFileSync(new URL("./usb-shim.js", import.meta.url), "utf8"), { navigator: nav });
  assert.equal(nav.usb, "nativo");
});

test("pareamento: getDevices vazio até requestDevice, mesmo objeto, persiste", async () => {
  const { usb, store } = load({ devices: [mb] });
  assert.deepEqual(await usb.getDevices(), []);
  const dev = await usb.requestDevice({ filters });
  assert.equal((await usb.getDevices())[0], dev);
  assert.match(store["dogocode.usb.paired"], /3368:516:ABC/);
  await assert.rejects(usb.requestDevice({ filters: [{ vendorId: 1 }] }), { name: "NotFoundError" });
});

test("open expõe configurations; transferIn repete fatias vazias; close encerra", async () => {
  const { usb } = load({ devices: [mb] });
  const dev = await usb.requestDevice({ filters });
  await dev.open();
  assert.equal(dev.configurations[0].interfaces[0].alternates[0].endpoints[0].packetSize, 64);
  const res = await dev.transferIn(1, 64);
  assert.deepEqual([...new Uint8Array(res.data.buffer)], [1, 2, 3]);
  assert.equal((await dev.transferOut(1, new Uint8Array([9, 9]))).bytesWritten, 2);
  await dev.close();
  await assert.rejects(dev.transferIn(1, 64), { name: "NotFoundError" });
});

test("hotplug: connect/disconnect só para pareados, sem evento no primeiro tick", async () => {
  const devices = [mb];
  const { usb, tick } = load({ devices });
  const dev = await usb.requestDevice({ filters });
  const seen = [];
  usb.addEventListener("connect", (e) => seen.push(["connect", e.device]));
  usb.addEventListener("disconnect", (e) => seen.push(["disconnect", e.device]));
  await tick(); // baseline
  assert.deepEqual(seen, []);
  devices.length = 0;
  await tick();
  assert.deepEqual(seen, [["disconnect", dev]]);
  devices.push({ ...mb, id: "1-2:9" }); // reenumerou com outro endereço
  await tick();
  assert.equal(seen[1][0], "connect");
  assert.equal(seen[1][1].id, "1-2:9");
});
