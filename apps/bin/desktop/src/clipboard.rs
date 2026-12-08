//! The clipboard (`docs/behaviour.md`, "Selection, clipboard and drag"):
//! `wl_data_device_manager`, for the selection only (dragging is not
//! offered yet).
//!
//! A program copies by offering a data source as the selection; the
//! window with the keyboard is offered it, and pastes by asking for it in
//! a type, through a pipe the source writes to. Text copied is also read
//! into the desktop at once, so it stays on the clipboard after the
//! program that copied it ends: then the desktop writes it itself.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Mutex;

use wayland_server::backend::ClientId;
use wayland_server::protocol::{
    wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_surface,
};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::Desktop;

/// The types text is offered in, the one asked for first.
pub const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];
/// Most text the desktop keeps of a copy.
const KEPT_MOST: usize = 4 << 20;

/// What is on the clipboard.
#[derive(Default)]
pub struct Clipboard {
    /// Every program's data device.
    pub devices: Vec<wl_data_device::WlDataDevice>,
    /// The program's source of what was copied last, while it lives.
    pub source: Option<wl_data_source::WlDataSource>,
    /// The types it was offered in.
    pub types: Vec<String>,
    /// Its text, as read so far, and the pipe it still comes through.
    pub text: Option<String>,
    reading: Option<(std::io::PipeReader, Vec<u8>)>,
}

impl Clipboard {
    /// What to wait on.
    pub fn fds(&self) -> Vec<BorrowedFd<'_>> {
        self.reading.iter().map(|(pipe, _)| pipe.as_fd()).collect()
    }

    /// Reads what has come of the copied text.
    pub fn serve(&mut self) {
        let Some((pipe, got)) = &mut self.reading else {
            return;
        };
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    got.extend_from_slice(&chunk[..n]);
                    if got.len() > KEPT_MOST {
                        // Too much to keep: the program alone has it.
                        self.reading = None;
                        return;
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let (_, got) = self.reading.take().expect("reading");
        self.text = String::from_utf8(got).ok();
    }

    /// `source` is the clipboard now: the one before is told it is not,
    /// and its text is read in.
    fn set(&mut self, source: Option<wl_data_source::WlDataSource>) {
        if let Some(old) = self.source.take()
            && Some(&old) != source.as_ref()
        {
            old.cancelled();
        }
        self.types = source
            .as_ref()
            .and_then(|s| s.data::<Mutex<Vec<String>>>())
            .map(|types| types.lock().unwrap().clone())
            .unwrap_or_default();
        self.text = None;
        self.reading = None;
        if let Some(source) = &source
            && let Some(kind) = TEXT.iter().find(|t| self.types.iter().any(|o| o == *t))
            && let Ok((reader, writer)) = std::io::pipe()
        {
            let _ = rustix::fs::fcntl_setfl(&reader, rustix::fs::OFlags::NONBLOCK);
            source.send(kind.to_string(), OwnedFd::from(writer).as_fd());
            self.reading = Some((reader, Vec::new()));
        }
        self.source = source;
    }

    /// The types there is something in: the source's while it lives, then
    /// text, if it was kept.
    fn offered(&self) -> Vec<String> {
        if self.source.is_some() {
            self.types.clone()
        } else if self.text.is_some() {
            TEXT.iter().map(|t| t.to_string()).collect()
        } else {
            Vec::new()
        }
    }
}

impl Desktop {
    /// Offers what is on the clipboard to the program that has `surface`,
    /// as it takes the keyboard.
    pub fn offer_selection(&mut self, surface: &wl_surface::WlSurface, dh: &DisplayHandle) {
        let Some(client) = surface.client() else {
            return;
        };
        let types = self.clipboard.offered();
        for device in &self.clipboard.devices {
            if device.client().as_ref() != Some(&client) {
                continue;
            }
            if types.is_empty() {
                device.selection(None);
                continue;
            }
            let Ok(offer) = client.create_resource::<wl_data_offer::WlDataOffer, _, Desktop>(
                dh,
                device.version(),
                (),
            ) else {
                continue;
            };
            device.data_offer(&offer);
            for kind in &types {
                offer.offer(kind.clone());
            }
            device.selection(Some(&offer));
        }
    }

    /// Tells the program with the keyboard what is on the clipboard now.
    pub fn selection_changed(&mut self, dh: &DisplayHandle) {
        self.clipboard_changed = false;
        if let Some(surface) = self.keyboard_focus.clone() {
            self.offer_selection(&surface, dh);
        }
    }
}

pub fn create_global(handle: &DisplayHandle) {
    handle.create_global::<Desktop, wl_data_device_manager::WlDataDeviceManager, ()>(3, ());
}

impl GlobalDispatch<wl_data_device_manager::WlDataDeviceManager, ()> for Desktop {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_data_device_manager::WlDataDeviceManager>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wl_data_device_manager::WlDataDeviceManager, ()> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        _: &wl_data_device_manager::WlDataDeviceManager,
        request: wl_data_device_manager::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_data_device_manager::Request::CreateDataSource { id } => {
                data_init.init(id, Mutex::new(Vec::<String>::new()));
            }
            wl_data_device_manager::Request::GetDataDevice { id, .. } => {
                let device = data_init.init(id, ());
                desktop.clipboard.devices.push(device);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, Mutex<Vec<String>>> for Desktop {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_data_source::WlDataSource,
        request: wl_data_source::Request,
        types: &Mutex<Vec<String>>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let wl_data_source::Request::Offer { mime_type } = request {
            types.lock().unwrap().push(mime_type);
        }
    }

    fn destroyed(
        desktop: &mut Self,
        _: ClientId,
        source: &wl_data_source::WlDataSource,
        _: &Mutex<Vec<String>>,
    ) {
        // Its program let go of it (or ended): what was read of it stays.
        if desktop.clipboard.source.as_ref() == Some(source) {
            desktop.clipboard.source = None;
            desktop.clipboard.serve();
            if desktop.clipboard.reading.is_some() {
                // Not all of it came: nothing is kept.
                desktop.clipboard.reading = None;
                desktop.clipboard.text = None;
            }
            desktop.clipboard_changed = true;
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for Desktop {
    fn request(
        desktop: &mut Self,
        client: &Client,
        _: &wl_data_device::WlDataDevice,
        request: wl_data_device::Request,
        _: &(),
        dh: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let wl_data_device::Request::SetSelection { source, .. } = request {
            // Only the program with the keyboard copies (the serial of a
            // key or press would say when; this is the gist of it).
            let focused = desktop
                .keyboard_focus
                .as_ref()
                .and_then(|surface| surface.client())
                .is_some_and(|owner| &owner == client);
            if !focused {
                if let Some(source) = source {
                    source.cancelled();
                }
                return;
            }
            desktop.clipboard.set(source);
            desktop.selection_changed(dh);
        }
    }

    fn destroyed(desktop: &mut Self, _: ClientId, device: &wl_data_device::WlDataDevice, _: &()) {
        desktop.clipboard.devices.retain(|d| d != device);
    }
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        _: &wl_data_offer::WlDataOffer,
        request: wl_data_offer::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let wl_data_offer::Request::Receive { mime_type, fd } = request {
            let clipboard = &desktop.clipboard;
            if let Some(source) = &clipboard.source {
                source.send(mime_type, fd.as_fd());
            } else if let Some(text) = clipboard.text.clone()
                && TEXT.contains(&mime_type.as_str())
            {
                // The program that copied it is gone: the desktop writes
                // it, beside, so a slow reader holds nothing up.
                std::thread::spawn(move || {
                    let mut pipe = std::fs::File::from(fd);
                    let _ = pipe.write_all(text.as_bytes());
                });
            }
        }
    }
}
