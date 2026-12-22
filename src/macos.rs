//! macOS integration that winit does not offer: hiding and showing the whole app (closing to the
//! menu bar), and `tidal:` / `spotify:` links, which macOS delivers as an Apple Event to the
//! running app instead of as a command-line argument.

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSBundle, NSString};

/// Hide the app with its window (as Cmd+H does). A click on its Dock icon brings both back.
pub fn hide() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).hide(None);
    }
}

/// Undo [`hide`] and bring the app to the front.
pub fn show() {
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.unhide(None);
        #[allow(deprecated, reason = "its successor `activate` needs macOS 14")]
        app.activateIgnoringOtherApps(true);
    }
}

/// `'GURL'`: the event class and id of "open this URL".
const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
/// `'----'`: the event's direct parameter, here the URL.
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OxytideLinkHandler"]
    struct LinkHandler;

    impl LinkHandler {
        #[unsafe(method(handleGetURLEvent:withReplyEvent:))]
        fn handle_get_url(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            // SAFETY: `paramDescriptorForKeyword:` takes an `AEKeyword` (u32) and may return nil.
            let param: Option<Retained<NSAppleEventDescriptor>> = unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
            let Some(url) = param.and_then(|d| d.stringValue()) else { return };
            let url = url.to_string();
            if crate::link::parse(&url).is_some() {
                // the same way in as a link from a second instance
                crate::ipc::forward(&url);
            }
        }
    }
);

/// Take the links macOS hands to the app (also the one it was started for). Call on the main
/// thread before the event loop runs.
pub fn listen_for_links() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: a plain `init` of an NSObject subclass without fields.
    let handler: Retained<LinkHandler> = unsafe { msg_send![LinkHandler::alloc(mtm), init] };
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // SAFETY: the selector is the handler's method with the signature the manager calls; event
    // class and id are `AEEventClass` and `AEEventID` (both u32).
    let () = unsafe {
        msg_send![&manager, setEventHandler: &*handler, andSelector: sel!(handleGetURLEvent:withReplyEvent:), forEventClass: GET_URL, andEventID: GET_URL]
    };
    // the manager does not keep it; it is needed as long as the app runs
    std::mem::forget(handler);
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSSetDefaultHandlerForURLScheme(scheme: *const NSString, bundle_id: *const NSString) -> i32;
}

/// Make Oxytide the app that opens `spotify:` and `tidal:` links. The bundle's Info.plist offers
/// it for both; this settles it when another app (TIDAL's own) offers them too. Switching the
/// setting off leaves the choice to macOS: there is no handler to give the schemes back to.
pub fn set_link_handler(enabled: bool) {
    if !enabled {
        return;
    }
    // only an app bundle can be a handler
    let Some(bundle_id) = NSBundle::mainBundle().bundleIdentifier() else { return };
    for scheme in ["spotify", "tidal"] {
        let scheme = NSString::from_str(scheme);
        // SAFETY: two valid NSStrings, which are CFStrings (toll-free bridged).
        let status = unsafe { LSSetDefaultHandlerForURLScheme(&raw const *scheme, &raw const *bundle_id) };
        if status != 0 {
            log::warn!("could not claim {scheme}: links (status {status})");
        }
    }
}
