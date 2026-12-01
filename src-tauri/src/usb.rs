//! O WebKitGTK (webview do Tauri no Linux) não tem WebUSB. Esta ponte expõe ao
//! `usb-shim.js` o pedaço de `navigator.usb` que o editor usa para o micro:bit.
//!
//! shortcut: só endpoints bulk (os da interface CMSIS-DAP do micro:bit) e dados
//! como array JSON; usar endpoints interrupt / IPC binário se outra placa precisar.
use nusb::descriptors::TransferType;
use nusb::transfer::{
    Buffer, Bulk, ControlIn, ControlOut, ControlType, Direction, In, Out, Recipient, TransferError,
};
use nusb::{Device, DeviceInfo, Endpoint, Interface, MaybeFuture};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::async_runtime::spawn_blocking;
use tauri::State;

/// Só expomos placas DAPLink/micro:bit ao webview, nunca o resto do USB da máquina.
const MICROBIT_VID: u16 = 0x0D28;
/// Leitura bloqueante em fatias: deixa `usb_close` liberar a interface logo.
const READ_SLICE: Duration = Duration::from_millis(250);
const IO_TIMEOUT: Duration = Duration::from_secs(2);

type Ep<D> = Arc<Mutex<Endpoint<Bulk, D>>>;

struct Open {
    dev: Device,
    // Interfaces reivindicadas precisam continuar vivas: o usbfs só aceita
    // control transfers para uma interface que este processo reivindicou.
    ifaces: Mutex<Vec<Interface>>,
    ins: Mutex<HashMap<u8, Ep<In>>>,
    outs: Mutex<HashMap<u8, Ep<Out>>>,
}

#[derive(Default)]
pub struct Usb(Mutex<HashMap<String, Arc<Open>>>);

fn err<T: Display>(e: T) -> String {
    e.to_string()
}

fn key(d: &DeviceInfo) -> String {
    format!("{}:{}", d.bus_id(), d.device_address())
}

fn find(id: &str) -> Result<DeviceInfo, String> {
    nusb::list_devices()
        .wait()
        .map_err(err)?
        .find(|d| d.vendor_id() == MICROBIT_VID && key(d) == id)
        .ok_or_else(|| "dispositivo não encontrado".to_string())
}

fn open_dev(state: &Usb, id: &str) -> Result<Arc<Open>, String> {
    let map = state.0.lock().unwrap();
    map.get(id).cloned().ok_or_else(|| "dispositivo não aberto".to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevInfo {
    id: String,
    vendor_id: u16,
    product_id: u16,
    serial_number: Option<String>,
    product_name: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EpInfo {
    endpoint_number: u8,
    direction: &'static str,
    #[serde(rename = "type")]
    kind: &'static str,
    packet_size: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AltInfo {
    alternate_setting: u8,
    interface_class: u8,
    interface_subclass: u8,
    interface_protocol: u8,
    endpoints: Vec<EpInfo>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IfaceInfo {
    interface_number: u8,
    alternates: Vec<AltInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    request_type: String,
    recipient: String,
    request: u8,
    value: u16,
    index: u16,
}

impl Setup {
    fn kinds(&self) -> (ControlType, Recipient) {
        let t = match self.request_type.as_str() {
            "class" => ControlType::Class,
            "vendor" => ControlType::Vendor,
            _ => ControlType::Standard,
        };
        let r = match self.recipient.as_str() {
            "interface" => Recipient::Interface,
            "endpoint" => Recipient::Endpoint,
            "other" => Recipient::Other,
            _ => Recipient::Device,
        };
        (t, r)
    }
}

#[tauri::command]
pub async fn usb_list() -> Result<Vec<DevInfo>, String> {
    Ok(nusb::list_devices()
        .wait()
        .map_err(err)?
        .filter(|d| d.vendor_id() == MICROBIT_VID)
        .map(|d| DevInfo {
            id: key(&d),
            vendor_id: d.vendor_id(),
            product_id: d.product_id(),
            serial_number: d.serial_number().map(str::to_string),
            product_name: d.product_string().map(str::to_string),
        })
        .collect())
}

/// Abre o dispositivo e devolve os descritores (o PXT lê `configurations` após `open()`).
#[tauri::command]
pub async fn usb_open(state: State<'_, Usb>, id: String) -> Result<Vec<IfaceInfo>, String> {
    let dev = find(&id)?.open().wait().map_err(err)?;
    let ifaces = dev
        .active_configuration()
        .map_err(err)?
        .interfaces()
        .map(|i| IfaceInfo {
            interface_number: i.interface_number(),
            alternates: i
                .alt_settings()
                .map(|a| AltInfo {
                    alternate_setting: a.alternate_setting(),
                    interface_class: a.class(),
                    interface_subclass: a.subclass(),
                    interface_protocol: a.protocol(),
                    endpoints: a
                        .endpoints()
                        .map(|e| EpInfo {
                            endpoint_number: e.address() & 0x0F,
                            direction: if e.direction() == Direction::In { "in" } else { "out" },
                            kind: match e.transfer_type() {
                                TransferType::Bulk => "bulk",
                                TransferType::Interrupt => "interrupt",
                                TransferType::Isochronous => "isochronous",
                                TransferType::Control => "control",
                            },
                            packet_size: e.max_packet_size(),
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();

    let open = Open {
        dev,
        ifaces: Mutex::default(),
        ins: Mutex::default(),
        outs: Mutex::default(),
    };
    state.0.lock().unwrap().insert(id, Arc::new(open));
    Ok(ifaces)
}

#[tauri::command]
pub async fn usb_claim(state: State<'_, Usb>, id: String, interface: u8) -> Result<(), String> {
    let open = open_dev(&state, &id)?;
    spawn_blocking(move || {
        // O Chrome também solta o driver do kernel (usbhid/cdc_acm) ao reivindicar.
        let iface = open.dev.detach_and_claim_interface(interface).wait().map_err(err)?;
        if let Some(alt) = iface.descriptor() {
            for e in alt.endpoints().filter(|e| e.transfer_type() == TransferType::Bulk) {
                let n = e.address() & 0x0F;
                if e.direction() == Direction::In {
                    let ep = iface.endpoint::<Bulk, In>(e.address()).map_err(err)?;
                    open.ins.lock().unwrap().insert(n, Arc::new(Mutex::new(ep)));
                } else {
                    let ep = iface.endpoint::<Bulk, Out>(e.address()).map_err(err)?;
                    open.outs.lock().unwrap().insert(n, Arc::new(Mutex::new(ep)));
                }
            }
        }
        open.ifaces.lock().unwrap().push(iface);
        Ok(())
    })
    .await
    .map_err(err)?
}

/// Libera o dispositivo depois que a leitura pendente (no máximo `READ_SLICE`) terminar.
#[tauri::command]
pub async fn usb_close(state: State<'_, Usb>, id: String) -> Result<(), String> {
    let open = state.0.lock().unwrap().remove(&id);
    if let Some(open) = open {
        spawn_blocking(move || {
            for ep in open.ins.lock().unwrap().values() {
                drop(ep.lock());
            }
        })
        .await
        .map_err(err)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn usb_control_in(
    state: State<'_, Usb>,
    id: String,
    setup: Setup,
    length: u16,
) -> Result<Vec<u8>, String> {
    let open = open_dev(&state, &id)?;
    spawn_blocking(move || {
        let (control_type, recipient) = setup.kinds();
        open.dev
            .control_in(
                ControlIn {
                    control_type,
                    recipient,
                    request: setup.request,
                    value: setup.value,
                    index: setup.index,
                    length,
                },
                IO_TIMEOUT,
            )
            .wait()
            .map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub async fn usb_control_out(
    state: State<'_, Usb>,
    id: String,
    setup: Setup,
    data: Vec<u8>,
) -> Result<usize, String> {
    let open = open_dev(&state, &id)?;
    spawn_blocking(move || {
        let (control_type, recipient) = setup.kinds();
        open.dev
            .control_out(
                ControlOut {
                    control_type,
                    recipient,
                    request: setup.request,
                    value: setup.value,
                    index: setup.index,
                    data: &data,
                },
                IO_TIMEOUT,
            )
            .wait()
            .map_err(err)?;
        Ok(data.len())
    })
    .await
    .map_err(err)?
}

/// `None` = nada chegou nesta fatia; o shim repete até o dispositivo fechar.
#[tauri::command]
pub async fn usb_transfer_in(
    state: State<'_, Usb>,
    id: String,
    endpoint: u8,
    length: usize,
) -> Result<Option<Vec<u8>>, String> {
    let ep = open_dev(&state, &id)?
        .ins
        .lock()
        .unwrap()
        .get(&endpoint)
        .cloned()
        .ok_or_else(|| "endpoint não reivindicado".to_string())?;
    spawn_blocking(move || {
        let mut ep = ep.lock().unwrap();
        let mps = ep.max_packet_size();
        // Transferências IN precisam ser múltiplo do tamanho do pacote.
        let c = ep.transfer_blocking(Buffer::new(length.div_ceil(mps).max(1) * mps), READ_SLICE);
        match c.status {
            Ok(()) => Ok(Some(c.buffer[..c.actual_len].to_vec())),
            // Cancelado por tempo, mas um pacote pode ter chegado junto: não perder.
            Err(TransferError::Cancelled) if c.actual_len > 0 => {
                Ok(Some(c.buffer[..c.actual_len].to_vec()))
            }
            Err(TransferError::Cancelled) => Ok(None),
            Err(e) => Err(err(e)),
        }
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub async fn usb_transfer_out(
    state: State<'_, Usb>,
    id: String,
    endpoint: u8,
    data: Vec<u8>,
) -> Result<usize, String> {
    let ep = open_dev(&state, &id)?
        .outs
        .lock()
        .unwrap()
        .get(&endpoint)
        .cloned()
        .ok_or_else(|| "endpoint não reivindicado".to_string())?;
    spawn_blocking(move || {
        let n = data.len();
        let c = ep.lock().unwrap().transfer_blocking(data.into(), IO_TIMEOUT);
        c.status.map_err(err)?;
        Ok(n)
    })
    .await
    .map_err(err)?
}

/// Registra o estado, os comandos e injeta o `navigator.usb` antes dos scripts da página.
pub fn install<R: tauri::Runtime>(b: tauri::Builder<R>) -> tauri::Builder<R> {
    let shim = tauri::plugin::Builder::<R>::new("usb-shim")
        .js_init_script(include_str!("../usb-shim.js").to_string())
        .build();
    b.plugin(shim)
        .manage(Usb::default())
        .invoke_handler(tauri::generate_handler![
            usb_list,
            usb_open,
            usb_claim,
            usb_close,
            usb_control_in,
            usb_control_out,
            usb_transfer_in,
            usb_transfer_out,
        ])
}
