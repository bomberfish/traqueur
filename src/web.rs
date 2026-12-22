//! The browser's way in: the page loads the module and this runs. Also
//! how files reach the app there, since a page has no file system to open.
//!
//! What is chosen or dropped is kept as the browser's own handles, which
//! cost next to nothing; a file's bytes are read when something needs them
//! (`fetch`) and let go afterwards.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    DataTransfer, DragEvent, Event, FileList, FileSystemDirectoryEntry, FileSystemDirectoryHandle, FileSystemEntry,
    FileSystemFileEntry, FileSystemFileHandle, FileSystemHandle, FileSystemHandleKind, HtmlInputElement,
};

use crate::config::ConfigFile;
use crate::track;

#[wasm_bindgen(start)]
pub fn start() {
    gpui_platform::web_init();
    // One thread: the page's own. Audio is rendered from the sound
    // callback and the frame loop instead of a thread of its own.
    crate::launch::run(gpui_platform::single_threaded_web(), ConfigFile::load(), Vec::new());
}

#[wasm_bindgen]
extern "C" {
    /// The File System Access API's folder chooser: Chromium only.
    #[wasm_bindgen(catch, js_namespace = window, js_name = showDirectoryPicker)]
    fn show_directory_picker() -> Result<js_sys::Promise, JsValue>;
}

/// Where a held file's bytes are to be had.
#[derive(Clone)]
enum Source {
    File(web_sys::File),
    Handle(FileSystemFileHandle),
}

thread_local! {
    static SOURCES: RefCell<HashMap<PathBuf, Source>> = RefCell::default();
    /// The folders picked so far, and the paths their files are under.
    static FOLDERS: RefCell<Vec<(FileSystemDirectoryHandle, PathBuf)>> = RefCell::default();
    static PLACES: Cell<u32> = const { Cell::new(0) };
    static INTAKE: RefCell<Option<UnboundedSender<Vec<PathBuf>>>> = const { RefCell::new(None) };
    /// The page's hidden choosers, of files and of a folder.
    static CHOOSERS: RefCell<Option<[HtmlInputElement; 2]>> = const { RefCell::new(None) };
}

/// A made-up directory of its own, so that two things of one name stay
/// apart.
fn new_place() -> PathBuf {
    let place = PLACES.replace(PLACES.get() + 1);
    Path::new("/held").join(place.to_string())
}

fn hold(path: PathBuf, size: f64, source: Source) {
    track::hold(path.clone(), size as u64);
    SOURCES.with_borrow_mut(|sources| sources.insert(path, source));
}

/// Reads a held file, and what goes with it, which can then be loaded for as
/// long as what is returned lives. `None` for a file the browser will not
/// give up (changed or gone since it was chosen).
pub async fn fetch(path: &Path) -> Option<Vec<Arc<[u8]>>> {
    let mut lent = vec![fetch_one(path).await?];
    for more in track::companions(path) {
        lent.extend(fetch_one(&more).await);
    }
    Some(lent)
}

async fn fetch_one(path: &Path) -> Option<Arc<[u8]>> {
    if let Some(bytes) = track::lent(path) {
        return Some(bytes);
    }
    let file = match SOURCES.with_borrow(|sources| sources.get(path).cloned())? {
        Source::File(file) => file,
        Source::Handle(handle) => JsFuture::from(handle.get_file()).await.ok()?.unchecked_into(),
    };
    let buffer = JsFuture::from(file.array_buffer()).await.ok()?;
    Some(track::lend(path, js_sys::Uint8Array::new(&buffer).to_vec()))
}

fn send(paths: Vec<PathBuf>) {
    INTAKE.with_borrow(|intake| {
        if let Some(sender) = intake {
            let _ = sender.unbounded_send(paths);
        }
    });
}

fn listed(files: Option<FileList>) -> Vec<web_sys::File> {
    let Some(files) = files else { return Vec::new() };
    (0..files.length()).filter_map(|index| files.get(index)).collect()
}

/// Takes the files of a chooser or a drop and returns the paths they are
/// held under.
fn take_files(files: Vec<web_sys::File>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    // Songs first, for what goes with one to be put beside it.
    let (more, songs): (Vec<_>, Vec<_>) =
        files.into_iter().partition(|file| track::is_companion(Path::new(&file.name())));
    for file in songs.into_iter().chain(more) {
        let name = file.name();
        let name = Path::new(&name).file_name().map_or_else(|| "module".into(), |name| name.to_os_string());
        let song = Path::new(&name).with_extension("");
        let song = paths.iter().find(|path| track::is_companion(Path::new(&name)) && path.file_name() == Some(song.as_os_str()));
        let path = song.map_or_else(|| new_place().join(&name), |song| song.with_file_name(&name));
        hold(path.clone(), file.size(), Source::File(file));
        paths.push(path);
    }
    paths
}

/// Takes what is dropped on the page: files, folders or some of each.
fn take_drop(transfer: &DataTransfer) {
    // Everything has to be asked for before the event is over: the browser
    // takes the list back then.
    let items = transfer.items();
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    for item in (0..items.length()).filter_map(|index| items.get(index)) {
        match item.webkit_get_as_entry() {
            Ok(Some(entry)) if entry.is_directory() => folders.push(entry),
            _ => files.extend(item.get_as_file().ok().flatten()),
        }
    }
    let mut paths = take_files(files);
    if folders.is_empty() {
        if !paths.is_empty() {
            send(paths);
        }
        return;
    }
    spawn_local(async move {
        for folder in folders {
            let path = new_place().join(folder.name());
            walk_dropped(folder.unchecked_into(), path.clone()).await;
            paths.push(path);
        }
        send(paths);
    });
}

/// Waits for one of the calls that answer through a pair of functions.
async fn answer(ask: impl FnOnce(&js_sys::Function, &js_sys::Function)) -> Result<JsValue, JsValue> {
    let mut ask = Some(ask);
    let promise = js_sys::Promise::new(&mut |done, failed| {
        if let Some(ask) = ask.take() {
            ask(&done, &failed);
        }
    });
    JsFuture::from(promise).await
}

/// Holds the modules in a dropped folder and those inside it. Unlike the
/// handles of a picked one, these every browser has.
async fn walk_dropped(directory: FileSystemDirectoryEntry, path: PathBuf) {
    let mut left = vec![(directory, path, 0)];
    while let Some((directory, path, depth)) = left.pop() {
        let reader = directory.create_reader();
        loop {
            // They come so many at a time, and none once there are no more.
            let some = answer(|done, failed| {
                let _ = reader.read_entries_with_callback_and_callback(done, failed);
            });
            let Ok(some) = some.await else { break };
            let some: js_sys::Array = some.unchecked_into();
            if some.length() == 0 {
                break;
            }
            for entry in some.iter() {
                let entry: FileSystemEntry = entry.unchecked_into();
                let name = entry.name();
                if hidden(&name) {
                    continue;
                }
                let path = path.join(&name);
                if entry.is_directory() {
                    if depth < track::MAX_DEPTH {
                        left.push((entry.unchecked_into(), path, depth + 1));
                    }
                } else if track::is_module(&path) || track::is_companion(&path) {
                    let entry: FileSystemFileEntry = entry.unchecked_into();
                    let Ok(file) = answer(|done, failed| entry.file_with_callback_and_callback(done, failed)).await
                    else {
                        continue;
                    };
                    let file: web_sys::File = file.unchecked_into();
                    hold(path, file.size(), Source::File(file));
                }
            }
        }
    }
}

/// Whether the walk of a folder passes over this name, as the one on disk
/// does.
fn hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// Takes the folder chosen through a file input, which lists every file in
/// it with its path from the folder.
fn take_folder(files: Option<FileList>) {
    let place = new_place();
    let mut root = None;
    for file in listed(files) {
        // Not in web-sys.
        let relative = js_sys::Reflect::get(&file, &"webkitRelativePath".into()).ok().and_then(|path| path.as_string());
        let Some(relative) = relative else { continue };
        let names: Vec<&str> = relative.split('/').collect();
        let [folder, rest @ ..] = names.as_slice() else { continue };
        root.get_or_insert_with(|| place.join(folder));
        if rest.len() > track::MAX_DEPTH + 1 || rest.iter().any(|name| hidden(name)) {
            continue;
        }
        let path = place.join(&relative);
        if track::is_module(&path) || track::is_companion(&path) {
            hold(path, file.size(), Source::File(file));
        }
    }
    if let Some(root) = root {
        send(vec![root]);
    }
}

/// Holds the modules in a picked directory and those inside it. What cannot
/// be read is passed over.
async fn walk(directory: FileSystemDirectoryHandle, path: PathBuf) {
    let mut left = vec![(directory, path, 0)];
    while let Some((directory, path, depth)) = left.pop() {
        let entries = directory.values();
        loop {
            let Ok(next) = entries.next() else { break };
            let Ok(next) = JsFuture::from(next).await else { break };
            let next: js_sys::IteratorNext = next.unchecked_into();
            if next.done() {
                break;
            }
            let entry: FileSystemHandle = next.value().unchecked_into();
            let name = entry.name();
            if hidden(&name) {
                continue;
            }
            let path = path.join(&name);
            if entry.kind() == FileSystemHandleKind::Directory {
                if depth < track::MAX_DEPTH {
                    left.push((entry.unchecked_into(), path, depth + 1));
                }
            } else if track::is_module(&path) || track::is_companion(&path) {
                let handle: FileSystemFileHandle = entry.unchecked_into();
                // For its size; the contents stay where they are.
                let Ok(file) = JsFuture::from(handle.get_file()).await else { continue };
                let file: web_sys::File = file.unchecked_into();
                hold(path, file.size(), Source::Handle(handle));
            }
        }
    }
}

/// The paths a picked directory is held under: the same as before if it has
/// been picked already, so that its songs are not added twice.
async fn place_of(directory: &FileSystemDirectoryHandle) -> PathBuf {
    for (other, path) in FOLDERS.with_borrow(Vec::clone) {
        let same = JsFuture::from(directory.is_same_entry(&other)).await;
        if same.is_ok_and(|same| same.is_truthy()) {
            return path;
        }
    }
    // The root of a disk has no name of its own.
    let name = directory.name();
    let name = if name.is_empty() || name.contains('/') { "folder" } else { &name };
    let path = new_place().join(name);
    FOLDERS.with_borrow_mut(|folders| folders.push((directory.clone(), path.clone())));
    path
}

/// Sets the page up to take files, chosen or dropped, and returns where
/// they arrive: each batch as paths that can be added to the playlist, of
/// files or of a folder.
pub fn intake() -> UnboundedReceiver<Vec<PathBuf>> {
    let (sender, receiver) = unbounded();
    INTAKE.with_borrow_mut(|intake| *intake = Some(sender));
    let Some(window) = web_sys::window() else { return receiver };
    let Some(document) = window.document() else { return receiver };

    // A file input is how any page may ask for files; it stays out of
    // sight and is clicked on the app's behalf.
    let chooser = |name: &str, folder: bool| {
        let input: HtmlInputElement = document.create_element("input").ok()?.dyn_into().ok()?;
        input.set_type("file");
        input.set_multiple(true);
        input.set_webkitdirectory(folder);
        input.set_hidden(true);
        input.set_name(name);
        let chosen = {
            let input = input.clone();
            Closure::<dyn FnMut(Event)>::new(move |_| {
                if folder {
                    take_folder(input.files());
                } else {
                    let paths = take_files(listed(input.files()));
                    if !paths.is_empty() {
                        send(paths);
                    }
                }
                // So that choosing the same again is still a change.
                input.set_value("");
            })
        };
        let _ = input.add_event_listener_with_callback("change", chosen.as_ref().unchecked_ref());
        chosen.forget();
        let _ = document.body()?.append_child(&input);
        Some(input)
    };
    if let (Some(files), Some(folder)) = (chooser("modules", false), chooser("folder", true)) {
        CHOOSERS.with_borrow_mut(|choosers| *choosers = Some([files, folder]));
    }

    // Files dropped on the page. Without the first handler the browser
    // would navigate to a dropped file instead.
    let over = Closure::<dyn FnMut(DragEvent)>::new(|event: DragEvent| event.prevent_default());
    let _ = window.add_event_listener_with_callback("dragover", over.as_ref().unchecked_ref());
    over.forget();
    let dropped = Closure::<dyn FnMut(DragEvent)>::new(|event: DragEvent| {
        event.prevent_default();
        if let Some(transfer) = event.data_transfer() {
            take_drop(&transfer);
        }
    });
    let _ = window.add_event_listener_with_callback("drop", dropped.as_ref().unchecked_ref());
    dropped.forget();
    receiver
}

/// Whether the page is out of sight, where the browser asks for no frames.
pub fn is_hidden() -> bool {
    web_sys::window().and_then(|window| window.document()).is_some_and(|document| document.hidden())
}

/// Whether the browser is built on Chromium, by the name it gives. (Chrome on
/// iOS, which is Safari inside, calls itself `CriOS`.) Its folder picker is no
/// sign of it: some Chromium browsers turn that off.
pub fn is_chromium() -> bool {
    thread_local! {
        static CHROMIUM: bool = web_sys::window()
            .and_then(|window| window.navigator().user_agent().ok())
            .is_some_and(|name| name.contains("Chrome/") || name.contains("Chromium/"));
    }
    CHROMIUM.with(|chromium| *chromium)
}

fn click_chooser(which: usize) {
    CHOOSERS.with_borrow(|choosers| {
        if let Some(choosers) = choosers {
            choosers[which].click();
        }
    });
}

/// Opens the browser's file chooser.
pub fn choose_files() {
    click_chooser(0);
}

/// Whether the browser lets a page read a folder where it is, rather than
/// through an upload field.
pub fn has_folder_picker() -> bool {
    thread_local! {
        static HAS: bool = web_sys::window().is_some_and(|window| {
            js_sys::Reflect::has(&window, &"showDirectoryPicker".into()).unwrap_or(false)
        });
    }
    HAS.with(|has| *has)
}

/// Asks for a folder to read. This has to be called while the page is
/// handling a click or a key, or the browser refuses.
pub fn choose_folder() {
    if !has_folder_picker() {
        return click_chooser(1);
    }
    let picked = show_directory_picker();
    spawn_local(async move {
        let picked = match picked {
            Ok(promise) => JsFuture::from(promise).await,
            Err(error) => Err(error),
        };
        match picked {
            Ok(directory) => {
                let directory: FileSystemDirectoryHandle = directory.unchecked_into();
                let path = place_of(&directory).await;
                walk(directory, path.clone()).await;
                send(vec![path]);
            }
            // Cancelling is one of these, and wants no remark.
            Err(error) => log::debug!("no folder picked: {error:?}"),
        }
    });
}
