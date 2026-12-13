//! File drag & drop on Wayland.
//!
//! winit 0.30 only delivers dropped files on X11, so on Wayland we listen for
//! `wl_data_device` events ourselves, on our own event queue that shares the
//! window's Wayland connection.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;

use crossbeam_channel::Sender;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};

pub enum DndEvent {
    Hover(bool),
    Drop(Vec<PathBuf>),
}

const URI_LIST: &str = "text/uri-list";

#[derive(Default)]
struct OfferData {
    mimes: Mutex<Vec<String>>,
}

struct State {
    manager: Option<WlDataDeviceManager>,
    seats: Vec<WlSeat>,
    devices: Vec<WlDataDevice>,
    current: Option<WlDataOffer>,
    selection: Option<WlDataOffer>,
    tx: Sender<DndEvent>,
    wake: Box<dyn Fn() + Send>,
    conn: Connection,
}

impl State {
    fn send(&self, e: DndEvent) {
        let _ = self.tx.send(e);
        (self.wake)();
    }
}

/// Start listening. `display` is the `wl_display*` of the window.
///
/// # Safety
/// `display` must be a valid `wl_display` pointer that outlives the program.
pub unsafe fn start(display: *mut std::ffi::c_void, tx: Sender<DndEvent>, wake: Box<dyn Fn() + Send>) {
    let addr = display as usize;
    std::thread::Builder::new()
        .name("wayland-dnd".into())
        .spawn(move || {
            let backend = unsafe {
                wayland_backend::sys::client::Backend::from_foreign_display(addr as *mut _)
            };
            let conn = Connection::from_backend(backend);
            if let Err(e) = run(conn, tx, wake) {
                eprintln!("wayland drag & drop unavailable: {e}");
            }
        })
        .ok();
}

fn run(conn: Connection, tx: Sender<DndEvent>, wake: Box<dyn Fn() + Send>) -> Result<(), String> {
    let mut queue = conn.new_event_queue::<State>();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut st = State {
        manager: None,
        seats: vec![],
        devices: vec![],
        current: None,
        selection: None,
        tx,
        wake,
        conn: conn.clone(),
    };
    queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
    let manager = st.manager.clone().ok_or("compositor has no wl_data_device_manager")?;
    for seat in st.seats.clone() {
        st.devices.push(manager.get_data_device(&seat, &qh, ()));
    }
    loop {
        queue.blocking_dispatch(&mut st).map_err(|e| e.to_string())?;
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(st: &mut Self, reg: &WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = ev {
            match interface.as_str() {
                "wl_data_device_manager" => {
                    st.manager = Some(reg.bind::<WlDataDeviceManager, _, _>(name, version.min(3), qh, ()));
                }
                "wl_seat" => {
                    let seat = reg.bind::<WlSeat, _, _>(name, version.min(5), qh, ());
                    if let Some(m) = &st.manager {
                        st.devices.push(m.get_data_device(&seat, qh, ()));
                    }
                    st.seats.push(seat);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(_: &mut Self, _: &WlSeat, _: wayland_client::protocol::wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: wayland_client::protocol::wl_data_device_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn has_uris(offer: &WlDataOffer) -> bool {
    offer
        .data::<OfferData>()
        .is_some_and(|d| d.mimes.lock().unwrap().iter().any(|m| m == URI_LIST))
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(st: &mut Self, _: &WlDataDevice, ev: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_data_device::Event::Enter { serial, id, .. } => {
                if let Some(old) = st.current.take() {
                    old.destroy();
                }
                if let Some(offer) = id {
                    if has_uris(&offer) {
                        offer.accept(serial, Some(URI_LIST.into()));
                        if offer.version() >= 3 {
                            offer.set_actions(DndAction::Copy, DndAction::Copy);
                        }
                        st.send(DndEvent::Hover(true));
                    } else {
                        offer.accept(serial, None);
                    }
                    st.current = Some(offer);
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(old) = st.current.take() {
                    old.destroy();
                }
                st.send(DndEvent::Hover(false));
            }
            wl_data_device::Event::Drop => {
                st.send(DndEvent::Hover(false));
                let Some(offer) = st.current.take() else { return };
                if !has_uris(&offer) {
                    offer.destroy();
                    return;
                }
                let Ok((mut reader, writer)) = std::io::pipe() else {
                    offer.destroy();
                    return;
                };
                {
                    use std::os::fd::AsFd;
                    offer.receive(URI_LIST.into(), writer.as_fd());
                }
                let _ = st.conn.flush();
                drop(writer);
                let tx = st.tx.clone();
                let conn = st.conn.clone();
                // Read off-thread so a slow source can't stall the event loop.
                let (done_tx, done_rx) = crossbeam_channel::bounded::<Vec<PathBuf>>(1);
                std::thread::spawn(move || {
                    let mut s = String::new();
                    let _ = reader.read_to_string(&mut s);
                    let _ = done_tx.send(parse_uri_list(&s));
                });
                let paths = done_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_default();
                if offer.version() >= 3 {
                    offer.finish();
                }
                offer.destroy();
                let _ = conn.flush();
                if !paths.is_empty() {
                    let _ = tx.send(DndEvent::Drop(paths));
                    (st.wake)();
                }
            }
            wl_data_device::Event::Selection { id } => {
                // Clipboard offers are created on our device too; free them.
                if let Some(old) = st.selection.take() {
                    old.destroy();
                }
                st.selection = id;
            }
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, OfferData::default()),
    ]);
}

impl Dispatch<WlDataOffer, OfferData> for State {
    fn event(_: &mut Self, _: &WlDataOffer, ev: wl_data_offer::Event, data: &OfferData, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_data_offer::Event::Offer { mime_type } = ev {
            data.mimes.lock().unwrap().push(mime_type);
        }
    }
}

fn parse_uri_list(s: &str) -> Vec<PathBuf> {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let rest = l.strip_prefix("file://")?;
            // Skip an optional host part ("file://hostname/path").
            let path = if rest.starts_with('/') { rest } else { &rest[rest.find('/')?..] };
            Some(PathBuf::from(percent_decode(path)))
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uri_list() {
        let p = parse_uri_list("# comment\r\nfile:///home/a/My%20Music/x%C3%A9.flac\r\nfile://host/tmp/b.mp3\r\nhttp://x/y\r\n");
        assert_eq!(p, vec![PathBuf::from("/home/a/My Music/xé.flac"), PathBuf::from("/tmp/b.mp3")]);
    }
}
