// navigator.usb mínimo para o WebKitGTK (Linux), sobre os comandos de src/usb.rs.
// O editor (PXT) só usa o que está aqui; o resto da API WebUSB não existe de propósito.
// shortcut: só filtra por vendorId/productId; sem seletor de dispositivo (usa o primeiro que casa).
(() => {
  if (navigator.usb) return; // WebView2/Chromium já tem WebUSB nativo

  const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);
  const PAIRED_KEY = "dogocode.usb.paired";
  const bytes = (a) =>
    Array.from(ArrayBuffer.isView(a) ? new Uint8Array(a.buffer, a.byteOffset, a.byteLength) : new Uint8Array(a ?? []));
  const view = (arr) => new DataView(new Uint8Array(arr).buffer);
  const notFound = (msg) => new DOMException(msg, "NotFoundError");

  // "Pareado" = o usuário já clicou em Conectar; persiste como o Chrome faz.
  let paired = new Set();
  try {
    paired = new Set(JSON.parse(localStorage.getItem(PAIRED_KEY) || "[]"));
  } catch (e) { /* storage indisponível: o pareamento vale só nesta sessão */ }
  const savePaired = () => {
    try { localStorage.setItem(PAIRED_KEY, JSON.stringify([...paired])); } catch (e) { /* idem */ }
  };
  const keyOf = (d) => `${d.vendorId}:${d.productId}:${d.serialNumber}`;

  class USBDevice {
    constructor(i) {
      this.id = i.id;
      this.vendorId = i.vendorId;
      this.productId = i.productId;
      this.serialNumber = i.serialNumber ?? "";
      this.productName = i.productName ?? "";
      this.manufacturerName = "";
      this.opened = false;
      this.configurations = [];
    }
    async open() {
      const interfaces = await invoke("usb_open", { id: this.id });
      this.configurations = [{
        configurationValue: 1,
        configurationName: "",
        interfaces: interfaces.map((i) => ({ ...i, claimed: false, alternate: i.alternates[0] })),
      }];
      this.opened = true;
    }
    async close() {
      this.opened = false; // encerra o laço de transferIn
      await invoke("usb_close", { id: this.id });
    }
    async forget() {
      paired.delete(keyOf(this));
      savePaired();
      if (this.opened) await this.close();
    }
    selectConfiguration() { return Promise.resolve(); } // o micro:bit tem uma única configuração, já ativa
    selectAlternateInterface() { return Promise.resolve(); }
    claimInterface(n) { return invoke("usb_claim", { id: this.id, interface: n }); }
    releaseInterface() { return Promise.resolve(); } // liberado no close()
    clearHalt() { return Promise.resolve(); }
    reset() { return Promise.resolve(); }
    async controlTransferIn(setup, length) {
      const data = await invoke("usb_control_in", { id: this.id, setup, length });
      return { status: "ok", data: view(data) };
    }
    async controlTransferOut(setup, data) {
      const bytesWritten = await invoke("usb_control_out", { id: this.id, setup, data: bytes(data) });
      return { status: "ok", bytesWritten };
    }
    async transferIn(endpoint, length) {
      // O Chrome espera sem limite; o Rust devolve null a cada fatia sem dados.
      while (this.opened) {
        const data = await invoke("usb_transfer_in", { id: this.id, endpoint, length });
        if (data) return { status: "ok", data: view(data) };
      }
      throw notFound("dispositivo fechado");
    }
    async transferOut(endpoint, data) {
      const bytesWritten = await invoke("usb_transfer_out", { id: this.id, endpoint, data: bytes(data) });
      return { status: "ok", bytesWritten };
    }
  }

  // Mesmo objeto para o mesmo aparelho: o editor compara `event.device == this.dev`.
  const cache = new Map();
  const present = async () =>
    (await invoke("usb_list")).map((i) => {
      if (!cache.has(i.id)) cache.set(i.id, new USBDevice(i));
      return cache.get(i.id);
    });

  const usb = new EventTarget();
  usb.getDevices = async () => (await present()).filter((d) => paired.has(keyOf(d)));
  usb.requestDevice = async ({ filters = [] } = {}) => {
    const match = (d) => filters.length === 0 || filters.some((f) =>
      (f.vendorId == null || f.vendorId === d.vendorId) && (f.productId == null || f.productId === d.productId));
    const dev = (await present()).find(match);
    if (!dev) throw notFound("Nenhum dispositivo compatível encontrado");
    paired.add(keyOf(dev));
    savePaired();
    return dev;
  };

  // Sem hotplug no WebKitGTK: detecta plugar/desplugar por polling.
  const fire = (type, device) => usb.dispatchEvent(Object.assign(new Event(type), { device }));
  let prev = null;
  setInterval(async () => {
    let now;
    try { now = new Map((await usb.getDevices()).map((d) => [d.id, d])); } catch (e) { return; }
    if (prev) {
      for (const [id, d] of now) if (!prev.has(id)) fire("connect", d);
      for (const [id, d] of prev) {
        if (now.has(id)) continue;
        d.opened = false;
        cache.delete(id);
        fire("disconnect", d);
      }
    }
    prev = now;
  }, 1000);

  Object.defineProperty(navigator, "usb", { value: usb, configurable: true });
})();
