//! Files for other programs (FPT's copy and drag of files, SPEC.md §3.2): onto the clipboard, and
//! dragged out of the window. Both hand over the photos by their paths; what another program does
//! with them is its own affair, and the photos stay where they are.
//!
//! egui's drag and drop stays inside its window, and winit has no drag out of one, so the system's is
//! called here: the shell of Windows, AppKit on macOS. On Linux a drag out of a window would have to
//! speak the X11 or Wayland protocol itself; there the clipboard is the way.
//!
//! Show in folder and Open with the default program are handed to the system here too ([`crate::reveal`]).

use crate::reveal::{self, Request, System};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// What the window asks of the desktop. The app uses [`Desktop::native`]; the window tests answer
/// themselves. An error says why it was not done.
#[derive(Clone)]
pub struct Desktop {
    /// Puts files onto the clipboard, to be pasted into a folder window or another program.
    pub copy: FilesTo,
    /// Begins to drag files out of the window, while the mouse button is down. `None` where that
    /// cannot be done.
    pub drag: Option<FilesTo>,
    /// Show in folder and Open with the default program ([`crate::reveal`]). It returns at once; the
    /// answer comes from another thread. An error says why it was not begun, and then no answer comes.
    pub hand: Hand,
}

pub type FilesTo = Rc<dyn Fn(&[PathBuf]) -> Result<(), String>>;

/// Hands a request to the system; the answer says whether it was done, and why not.
pub type Hand = Rc<dyn Fn(Request, Answer) -> Result<(), String>>;
pub type Answer = Box<dyn FnOnce(Result<(), String>) + Send>;

impl Desktop {
    pub fn native() -> Desktop {
        // X11 asks the program that holds the clipboard for what is on it when it is pasted: the
        // clipboard is kept open as long as the window is.
        let clipboard: RefCell<Option<arboard::Clipboard>> = RefCell::new(None);
        Desktop {
            copy: Rc::new(move |files| {
                let mut clipboard = clipboard.borrow_mut();
                let clipboard = match &mut *clipboard {
                    Some(open) => open,
                    none => none.insert(arboard::Clipboard::new().map_err(|e| e.to_string())?),
                };
                clipboard.set().file_list(files).map_err(|e| e.to_string())
            }),
            drag: drag(),
            hand: Rc::new(|request, answer| {
                let steps = reveal::plan(System::this(), &request);
                std::thread::Builder::new()
                    .name("show in folder".to_string())
                    .spawn(move || answer(reveal::run(&steps)))
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }),
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn drag() -> Option<FilesTo> {
    None
}

#[cfg(windows)]
fn drag() -> Option<FilesTo> {
    Some(Rc::new(|files| {
        shell::drag(files).map_err(|e| format!("Windows does not drag them: {}", e.message()))
    }))
}

/// The drag of the Windows shell. An exception to the workspace rule `unsafe_code = "deny"`: no safe
/// function begins one.
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod shell {
    use std::path::PathBuf;
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, IDropSource, OleInitialize, OleUninitialize};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        BHID_DataObject, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
    };
    use windows::core::{Error, HSTRING, Result};

    /// The shell's names of files, which it allocates.
    struct Names(Vec<*const ITEMIDLIST>);

    impl Drop for Names {
        fn drop(&mut self) {
            for name in &self.0 {
                // SAFETY: each was made by `ILCreateFromPathW` and is freed once.
                unsafe { ILFree(Some(*name)) };
            }
        }
    }

    /// What a drop target is given: the files, as the Explorer gives them.
    pub fn data_object(files: &[PathBuf]) -> Result<IDataObject> {
        let mut names = Names(Vec::new());
        for file in files {
            // SAFETY: the path is NUL-terminated and lives through the call.
            let name = unsafe { ILCreateFromPathW(&HSTRING::from(file.as_os_str())) };
            if name.is_null() {
                return Err(Error::from_thread());
            }
            names.0.push(name);
        }
        // SAFETY: the names live through both calls; the result is an object of its own.
        unsafe { SHCreateShellItemArrayFromIDLists(&names.0)?.BindToHandler(None, &BHID_DataObject) }
    }

    /// Drags the files until they are dropped or the drag is given up. Only copying is offered:
    /// where the photos are is FastTagger's to change ("Move to").
    pub fn drag(files: &[PathBuf]) -> Result<()> {
        // SAFETY: the window's thread has done this already (winit, for the drop of files); it is
        // counted.
        unsafe { OleInitialize(None)? };
        let done = data_object(files).and_then(|data| {
            // SAFETY: the object lives through the call, which returns when the drag is over.
            unsafe { SHDoDragDrop(None, &data, None::<&IDropSource>, DROPEFFECT_COPY) }.map(|_| ())
        });
        // SAFETY: pairs with the call above.
        unsafe { OleUninitialize() };
        done
    }
}

#[cfg(target_os = "macos")]
fn drag() -> Option<FilesTo> {
    Some(Rc::new(appkit::drag))
}

/// The drag of AppKit. An exception to the workspace rule `unsafe_code = "deny"`: a class of one's own,
/// which AppKit asks what may be done with the files, is defined with it.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod appkit {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{
        NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource,
        NSEventType, NSPasteboardWriting, NSWorkspace,
    };
    use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL};
    use std::path::PathBuf;

    define_class!(
        // SAFETY: NSObject has no requirements for a subclass, and this one has no state.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        struct DragSource;

        unsafe impl NSObjectProtocol for DragSource {}

        unsafe impl NSDraggingSource for DragSource {
            #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
            fn allowed(&self, _session: &NSDraggingSession, _context: NSDraggingContext) -> NSDragOperation {
                NSDragOperation::Copy
            }
        }
    );

    impl DragSource {
        fn new(thread: MainThreadMarker) -> Retained<DragSource> {
            // SAFETY: `init` of NSObject takes nothing and returns the object.
            unsafe { msg_send![DragSource::alloc(thread), init] }
        }
    }

    thread_local! {
        /// The session does not keep its source.
        static SOURCE: std::cell::OnceCell<Retained<DragSource>> = const { std::cell::OnceCell::new() };
    }

    pub fn drag(files: &[PathBuf]) -> Result<(), String> {
        let not_now = || "macOS does not drag them now".to_string();
        let thread = MainThreadMarker::new().ok_or_else(not_now)?;
        let app = NSApplication::sharedApplication(thread);
        // egui reacts to the pointer while it draws the next frame: the event that AppKit handed out
        // last is the move of the mouse with its button down, which a drag session needs. Anything else
        // is not begun on.
        let event = app.currentEvent().ok_or_else(not_now)?;
        if !matches!(
            event.r#type(),
            NSEventType::LeftMouseDragged | NSEventType::LeftMouseDown
        ) {
            return Err(not_now());
        }
        let window = event.window(thread).or_else(|| app.keyWindow()).ok_or_else(not_now)?;
        let view = window.contentView().ok_or_else(not_now)?;
        let at = view.convertPoint_fromView(event.locationInWindow(), None);
        let workspace = NSWorkspace::sharedWorkspace();
        let items: Vec<Retained<NSDraggingItem>> = files
            .iter()
            .filter_map(|file| {
                let path = NSString::from_str(file.to_str()?);
                let url = NSURL::fileURLWithPath(&path);
                let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*url);
                let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
                let frame = NSRect::new(NSPoint::new(at.x - 16.0, at.y - 16.0), NSSize::new(32.0, 32.0));
                let icon = workspace.iconForFile(&path);
                // SAFETY: an image is one of the things that AppKit documents as the contents.
                unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
                Some(item)
            })
            .collect();
        if items.is_empty() {
            return Err(not_now());
        }
        SOURCE.with(|source| {
            let source = source.get_or_init(|| DragSource::new(thread));
            view.beginDraggingSessionWithItems_event_source(
                &NSArray::from_retained_slice(&items),
                &event,
                ProtocolObject::from_ref(&**source),
            );
        });
        Ok(())
    }
}

/// What a drop target is given, looked at as a target does. (The drag itself needs a desktop and a mouse.)
#[cfg(all(test, windows))]
#[allow(unsafe_code)]
mod tests {
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::{CF_HDROP, OleInitialize, OleUninitialize, ReleaseStgMedium};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    #[test]
    fn a_drop_target_is_given_the_files_by_their_paths() {
        let folder = tempfile::tempdir().unwrap();
        let files: Vec<_> = ["a b é.jpg", "c.jpg"]
            .iter()
            .map(|name| folder.path().join(name))
            .collect();
        for file in &files {
            std::fs::write(file, b"a photo").unwrap();
        }
        // SAFETY: paired with the call at the end, on this thread.
        unsafe { OleInitialize(None).unwrap() };
        let mut given = Vec::new();
        {
            let data = super::shell::data_object(&files).unwrap();
            let wanted = FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            // SAFETY: the format is complete, and what comes is released below.
            unsafe {
                let mut medium: STGMEDIUM = data.GetData(&wanted).unwrap();
                let drop = HDROP(medium.u.hGlobal.0);
                for index in 0..DragQueryFileW(drop, u32::MAX, None) {
                    let mut name = [0u16; 1024];
                    let length = DragQueryFileW(drop, index, Some(&mut name)) as usize;
                    given.push(std::path::PathBuf::from(String::from_utf16(&name[..length]).unwrap()));
                }
                ReleaseStgMedium(&mut medium);
            }
        }
        // SAFETY: pairs with the call above; the objects are gone.
        unsafe { OleUninitialize() };
        let real = |files: &[std::path::PathBuf]| -> Vec<_> {
            files.iter().map(|file| std::fs::canonicalize(file).unwrap()).collect()
        };
        assert_eq!(real(&given), real(&files));
    }
}
