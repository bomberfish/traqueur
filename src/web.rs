//! The browser's way in: the page loads the module and this runs. Also
//! how files reach the app there, since a page has no file system to open.

use std::cell::RefCell;
use std::path::PathBuf;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{DragEvent, Event, FileList, HtmlInputElement};

use crate::config::ConfigFile;

#[wasm_bindgen(start)]
pub fn start() {
    gpui_platform::web_init();
    // One thread: the page's own. Audio is rendered from the sound
    // callback and the frame loop instead of a thread of its own.
    crate::launch::run(gpui_platform::single_threaded_web(), ConfigFile::load(), Vec::new());
}

thread_local! {
    /// The page's hidden file chooser.
    static CHOOSER: RefCell<Option<HtmlInputElement>> = const { RefCell::new(None) };
}

/// Reads the files of a chooser or a drop into memory and passes on the
/// paths they are held under.
fn take(files: Option<FileList>, sender: UnboundedSender<Vec<PathBuf>>) {
    let Some(files) = files else { return };
    let files: Vec<web_sys::File> = (0..files.length()).filter_map(|index| files.get(index)).collect();
    if files.is_empty() {
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let mut paths = Vec::new();
        for file in files {
            let Ok(buffer) = JsFuture::from(file.array_buffer()).await else { continue };
            let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
            paths.push(crate::track::hold(&file.name(), bytes));
        }
        if !paths.is_empty() {
            let _ = sender.unbounded_send(paths);
        }
    });
}

/// Sets the page up to take files, chosen or dropped, and returns where
/// they arrive: each batch as paths `track::load` can read.
pub fn intake() -> UnboundedReceiver<Vec<PathBuf>> {
    let (sender, receiver) = unbounded();
    let Some(window) = web_sys::window() else { return receiver };
    let Some(document) = window.document() else { return receiver };

    // A file input is the one way a page may ask for files; it stays out
    // of sight and is clicked on the app's behalf.
    if let Some(input) = document.create_element("input").ok().and_then(|element| element.dyn_into::<HtmlInputElement>().ok())
    {
        input.set_type("file");
        input.set_multiple(true);
        input.set_hidden(true);
        input.set_name("modules");
        let chosen = {
            let (input, sender) = (input.clone(), sender.clone());
            Closure::<dyn FnMut(Event)>::new(move |_| {
                take(input.files(), sender.clone());
                // So that choosing the same file again is still a change.
                input.set_value("");
            })
        };
        let _ = input.add_event_listener_with_callback("change", chosen.as_ref().unchecked_ref());
        chosen.forget();
        if let Some(body) = document.body() {
            let _ = body.append_child(&input);
        }
        CHOOSER.with(|chooser| *chooser.borrow_mut() = Some(input));
    }

    // Files dropped on the page. Without the first handler the browser
    // would navigate to a dropped file instead.
    let over = Closure::<dyn FnMut(DragEvent)>::new(|event: DragEvent| event.prevent_default());
    let _ = window.add_event_listener_with_callback("dragover", over.as_ref().unchecked_ref());
    over.forget();
    let dropped = Closure::<dyn FnMut(DragEvent)>::new(move |event: DragEvent| {
        event.prevent_default();
        take(event.data_transfer().and_then(|transfer| transfer.files()), sender.clone());
    });
    let _ = window.add_event_listener_with_callback("drop", dropped.as_ref().unchecked_ref());
    dropped.forget();
    receiver
}

/// Opens the browser's file chooser.
pub fn choose_files() {
    CHOOSER.with(|chooser| {
        if let Some(input) = chooser.borrow().as_ref() {
            input.click();
        }
    });
}
