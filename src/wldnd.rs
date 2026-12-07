//! Dropping files onto the window under Wayland.
//!
//! winit (the windowing library under egui) only delivers dropped files on X11, Windows and
//! macOS. On Wayland the drop never reaches the app. So, like smithay-clipboard does for the
//! clipboard, we open our own event queue on the window's Wayland connection, get a
//! `wl_data_device` for each seat, and take drops of `text/uri-list` (what file managers
//! offer) ourselves. Drops are only accepted while `accepting` is set, so the cursor
//! doesn't promise a copy over parts of the window that ignore drops.

use std::io::Read;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use wayland_client::backend::Backend;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};

const URI_LIST: &str = "text/uri-list";

/// `SGL_DEBUG_DND=1` prints what the listener sees, for tracking down drop problems.
fn debug(msg: impl FnOnce() -> String) {
    if std::env::var_os("SGL_DEBUG_DND").is_some() {
        eprintln!("[wayland-dnd] {}", msg());
    }
}

#[derive(Debug, PartialEq)]
pub enum DndEvent {
    /// Something droppable is over the window (true) or left it (false).
    Hover(bool),
    Dropped(Vec<PathBuf>),
}

/// Starts listening for drops on the Wayland display behind `display_ptr` (a
/// `*mut wl_display`). Events go to `tx`; `wake` is called after each so the UI repaints.
///
/// # Safety
/// `display_ptr` must be the window's live `wl_display`, valid for the rest of the program.
pub unsafe fn spawn(
    display_ptr: *mut std::ffi::c_void,
    accepting: Arc<AtomicBool>,
    tx: Sender<DndEvent>,
    wake: impl Fn() + Send + 'static,
) {
    let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
    let conn = Connection::from_backend(backend);
    let _ = std::thread::Builder::new()
        .name("wayland-dnd".into())
        .spawn(move || {
            let mut queue = conn.new_event_queue();
            let qh = queue.handle();
            conn.display().get_registry(&qh, ());
            let mut state = State {
                conn: conn.clone(),
                accepting,
                tx,
                wake: Box::new(wake),
                manager: None,
                seats: Vec::new(),
                devices: Vec::new(),
                offer: None,
            };
            // Errors mean the connection is gone (the window closed): just stop.
            while queue.blocking_dispatch(&mut state).is_ok() {}
        });
}

struct State {
    conn: Connection,
    accepting: Arc<AtomicBool>,
    tx: Sender<DndEvent>,
    wake: Box<dyn Fn() + Send>,
    manager: Option<WlDataDeviceManager>,
    seats: Vec<WlSeat>,
    devices: Vec<WlDataDevice>,
    /// The offer being dragged over the window, if it has files.
    offer: Option<WlDataOffer>,
}

impl State {
    fn send(&self, e: DndEvent) {
        let _ = self.tx.send(e);
        (self.wake)();
    }

    /// One data device per seat, once both are known (they can arrive in any order).
    fn add_devices(&mut self, qh: &QueueHandle<Self>) {
        let Some(manager) = &self.manager else { return };
        while self.devices.len() < self.seats.len() {
            let seat = &self.seats[self.devices.len()];
            self.devices.push(manager.get_data_device(seat, qh, ()));
        }
    }
}

/// The MIME types an offer advertised.
#[derive(Default)]
struct OfferMimes(Mutex<Vec<String>>);

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if matches!(interface.as_str(), "wl_seat" | "wl_data_device_manager") {
                debug(|| format!("global {interface} v{version}"));
            }
            match interface.as_str() {
                "wl_data_device_manager" if state.manager.is_none() => {
                    state.manager = Some(registry.bind(name, version.min(3), qh, ()));
                    state.add_devices(qh);
                }
                "wl_seat" => {
                    state
                        .seats
                        .push(registry.bind(name, version.min(5), qh, ()));
                    state.add_devices(qh);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: <WlDataDeviceManager as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataOffer, OfferMimes> for State {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        mimes: &OfferMimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            mimes.0.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        debug(|| format!("{event:?}"));
        match event {
            wl_data_device::Event::Enter { serial, id, .. } => {
                if let Some(old) = state.offer.take() {
                    old.destroy();
                }
                let Some(offer) = id else { return };
                let mimes = offer
                    .data::<OfferMimes>()
                    .map(|m| m.0.lock().unwrap().clone())
                    .unwrap_or_default();
                debug(|| format!("offer types {mimes:?}"));
                let has_files = mimes.iter().any(|t| t == URI_LIST);
                if has_files && state.accepting.load(Ordering::Relaxed) {
                    offer.accept(serial, Some(URI_LIST.into()));
                    if offer.version() >= 3 {
                        offer.set_actions(DndAction::Copy, DndAction::Copy);
                    }
                    state.offer = Some(offer);
                    state.send(DndEvent::Hover(true));
                } else {
                    // Say no, so the cursor doesn't promise a drop that does nothing.
                    offer.accept(serial, None);
                    offer.destroy();
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(offer) = state.offer.take() {
                    offer.destroy();
                    state.send(DndEvent::Hover(false));
                }
            }
            wl_data_device::Event::Drop => {
                let Some(offer) = state.offer.take() else {
                    return;
                };
                let paths = receive_uris(&state.conn, &offer).unwrap_or_else(|e| {
                    debug(|| format!("reading the drop failed: {e}"));
                    Vec::new()
                });
                debug(|| format!("dropped {paths:?}"));
                if offer.version() >= 3 {
                    offer.finish();
                }
                offer.destroy();
                state.send(DndEvent::Hover(false));
                if !paths.is_empty() {
                    state.send(DndEvent::Dropped(paths));
                }
            }
            // Clipboard offers: not ours to keep.
            wl_data_device::Event::Selection { id: Some(offer) } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, OfferMimes::default()),
    ]);
}

/// Asks the drag source for its file list and reads it from a pipe.
fn receive_uris(conn: &Connection, offer: &WlDataOffer) -> std::io::Result<Vec<PathBuf>> {
    let (mut read, write) = std::io::pipe()?;
    offer.receive(URI_LIST.into(), write.as_fd());
    conn.flush().map_err(std::io::Error::other)?;
    // Our copy of the write end must close, or the read below never ends.
    drop(write);
    let mut text = String::new();
    read.read_to_string(&mut text)?;
    Ok(parse_uri_list(&text))
}

/// `text/uri-list`: one URI per line (CRLF), `#` lines are comments. Only local files count.
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let rest = l.strip_prefix("file://")?;
            // file:///path or file://localhost/path
            let path = rest.strip_prefix("localhost").unwrap_or(rest);
            path.starts_with('/')
                .then(|| PathBuf::from(percent_decode(path)))
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_manager_uri_lists() {
        let text = "# from Dolphin\r\nfile:///home/j/Downloads/Content%20Patcher%202.4.0.zip\r\nfile://localhost/home/j/My%20Mod/\r\nhttps://example.com/x.zip\r\nfile:///home/j/%E2%9C%93.zip\r\n";
        assert_eq!(
            parse_uri_list(text),
            [
                PathBuf::from("/home/j/Downloads/Content Patcher 2.4.0.zip"),
                PathBuf::from("/home/j/My Mod/"),
                PathBuf::from("/home/j/✓.zip"),
            ]
        );
        // A stray % that isn't an escape is kept as is.
        assert_eq!(
            parse_uri_list("file:///a/100%.zip"),
            [PathBuf::from("/a/100%.zip")]
        );
        assert!(parse_uri_list("").is_empty());
    }
}
