//! An explicitly requested write to a verified macOS accessibility field.
use std::ffi::c_void;
use std::ptr;

use core_foundation::base::{CFType, CFTypeID, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::{CFString, CFStringRef};
use futures::channel::mpsc::UnboundedSender;
use objc2_app_kit::NSWorkspace;

type AxRef = CFTypeRef;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AxRef;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementGetPid(element: AxRef, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(element: AxRef, timeout: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: AxRef,
        name: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementIsAttributeSettable(element: AxRef, name: CFStringRef, yes: *mut u8) -> i32;
    fn AXUIElementSetAttributeValue(element: AxRef, name: CFStringRef, value: CFTypeRef) -> i32;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetError {
    Permission,
    Unsupported,
    Changed,
    Failed,
}

impl TargetError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Permission => "Autofill needs macOS Accessibility permission.",
            Self::Unsupported => "Focus a supported native password field to use Autofill.",
            Self::Changed => "Autofill cancelled because the target changed.",
            Self::Failed => "The application did not accept the password.",
        }
    }
}

pub struct NativeTarget {
    pid: i32,
    bundle: String,
    window: CFType,
    field: CFType,
}

impl NativeTarget {
    pub fn capture() -> Result<Self, TargetError> {
        // This preflight only queries the grant and never opens Settings.
        if !unsafe { AXIsProcessTrusted() } {
            return Err(TargetError::Permission);
        }
        let app = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .ok_or(TargetError::Unsupported)?;
        let pid = app.processIdentifier();
        let bundle = app
            .bundleIdentifier()
            .ok_or(TargetError::Unsupported)?
            .to_string();
        // AX roles do not authenticate browser origins. Start with a known system app
        // in its system location, whose connection dialog uses AppKit fields.
        if !supported_app(
            &bundle,
            app.bundleURL()
                .and_then(|url| url.path())
                .as_deref()
                .map(|p| p.to_string())
                .as_deref(),
        ) {
            return Err(TargetError::Unsupported);
        }
        let app = unsafe { AXUIElementCreateApplication(pid) };
        let app = own(app).ok_or(TargetError::Unsupported)?;
        let window = element(&app, "AXFocusedWindow").ok_or(TargetError::Unsupported)?;
        let field = element(&app, "AXFocusedUIElement").ok_or(TargetError::Unsupported)?;
        if !is_target(pid, &window, &field) {
            return Err(TargetError::Unsupported);
        }
        Ok(Self {
            pid,
            bundle,
            window,
            field,
        })
    }

    pub fn app_name(&self) -> &'static str {
        "Screen Sharing"
    }

    pub fn validate(&self) -> Result<(), TargetError> {
        let fresh = Self::capture().map_err(|error| match error {
            TargetError::Permission => error,
            _ => TargetError::Changed,
        })?;
        if fresh.pid == self.pid
            && fresh.bundle == self.bundle
            && fresh.window == self.window
            && fresh.field == self.field
        {
            Ok(())
        } else {
            Err(TargetError::Changed)
        }
    }

    pub fn fill(&self, value: &str) -> Result<(), TargetError> {
        self.validate()?;
        let attribute = CFString::new("AXValue");
        let value = CFString::new(value);
        let status = unsafe {
            AXUIElementSetAttributeValue(
                self.field.as_CFTypeRef(),
                attribute.as_concrete_TypeRef(),
                value.as_CFTypeRef(),
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(TargetError::Failed)
        }
    }
}

fn supported_app(bundle: &str, path: Option<&str>) -> bool {
    bundle == "com.apple.ScreenSharing"
        && path == Some("/System/Applications/Utilities/Screen Sharing.app")
}

fn own(value: CFTypeRef) -> Option<CFType> {
    (!value.is_null()).then(|| {
        // The AX create/copy APIs return one owned Core Foundation reference.
        unsafe { CFType::wrap_under_create_rule(value) }
    })
}

fn attribute(element: &CFType, label: &str) -> Option<CFType> {
    let name = CFString::new(label);
    let mut value = ptr::null();
    let result = unsafe {
        AXUIElementCopyAttributeValue(
            element.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            &mut value,
        )
    };
    (result == 0).then(|| own(value)).flatten()
}

fn element(parent: &CFType, name: &str) -> Option<CFType> {
    let element = attribute(parent, name)?;
    if element.type_of() != unsafe { AXUIElementGetTypeID() } {
        return None;
    }
    // A hung application must not hang the chooser.
    (unsafe { AXUIElementSetMessagingTimeout(element.as_CFTypeRef(), 0.3) } == 0).then_some(element)
}

fn attribute_is(element: &CFType, name: &str, expected: &str) -> bool {
    attribute(element, name)
        .and_then(|value| value.downcast::<CFString>())
        .is_some_and(|value| value == CFString::new(expected))
}

fn attribute_true(element: &CFType, name: &str) -> bool {
    attribute(element, name)
        .and_then(|value| value.downcast::<CFBoolean>())
        .is_some_and(|value| value == CFBoolean::true_value())
}

fn belongs_to(element: &CFType, expected: i32) -> bool {
    let mut pid = 0;
    (unsafe { AXUIElementGetPid(element.as_CFTypeRef(), &mut pid) }) == 0 && pid == expected
}

fn is_target(pid: i32, window: &CFType, field: &CFType) -> bool {
    let name = CFString::new("AXValue");
    let mut settable = 0;
    belongs_to(window, pid)
        && belongs_to(field, pid)
        && attribute_is(window, "AXRole", "AXWindow")
        && attribute_is(field, "AXRole", "AXTextField")
        && attribute_is(field, "AXSubrole", "AXSecureTextField")
        && attribute_true(field, "AXEnabled")
        && attribute_true(field, "AXFocused")
        && element(field, "AXWindow").is_some_and(|owner| owner == *window)
        && native_ancestry(pid, window, field)
        && (unsafe {
            AXUIElementIsAttributeSettable(
                field.as_CFTypeRef(),
                name.as_concrete_TypeRef(),
                &mut settable,
            )
        }) == 0
        && settable != 0
}

fn native_ancestry(pid: i32, window: &CFType, field: &CFType) -> bool {
    let mut current = field.clone();
    for _ in 0..12 {
        let Some(parent) = element(&current, "AXParent") else {
            return false;
        };
        if parent == *window {
            return true;
        }
        if !belongs_to(&parent, pid)
            || !(attribute_is(&parent, "AXRole", "AXGroup")
                || attribute_is(&parent, "AXRole", "AXSheet")
                || attribute_is(&parent, "AXRole", "AXSplitGroup"))
        {
            return false;
        }
        current = parent;
    }
    false
}

type EventRef = *mut c_void;
type EventHandler = unsafe extern "C" fn(EventRef, EventRef, *mut c_void) -> i32;

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(C)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

const EVENT_NOT_HANDLED: i32 = -9874;
const EVENT_TYPE: EventType = EventType {
    class: u32::from_be_bytes(*b"keyb"),
    kind: 6, // kEventHotKeyReleased, preventing repeat while held.
};
const HOTKEY_ID: HotKeyId = HotKeyId {
    signature: u32::from_be_bytes(*b"FWaf"),
    id: 1,
};

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> EventRef;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: HotKeyId,
        target: EventRef,
        options: u32,
        hotkey: *mut EventRef,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey: EventRef) -> i32;
    fn InstallEventHandler(
        target: EventRef,
        handler: EventHandler,
        event_count: u32,
        events: *const EventType,
        data: *mut c_void,
        handle: *mut EventRef,
    ) -> i32;
    fn RemoveEventHandler(handle: EventRef) -> i32;
    fn GetEventParameter(
        event: EventRef,
        name: u32,
        want_type: u32,
        actual_type: *mut u32,
        limit: usize,
        size: *mut usize,
        data: *mut c_void,
    ) -> i32;
}

pub struct Hotkey {
    hotkey: EventRef,
    handler: EventRef,
    _signal: Box<UnboundedSender<()>>,
}

impl Hotkey {
    pub fn register(sender: UnboundedSender<()>) -> Result<Self, i32> {
        let mut signal = Box::new(sender);
        let mut handler = ptr::null_mut();
        let mut hotkey = ptr::null_mut();
        // Carbon delivers just the registered shortcut to the app's run loop.
        // `signal` stays alive until after RemoveEventHandler in Drop.
        let result = unsafe {
            let target = GetApplicationEventTarget();
            let result = InstallEventHandler(
                target,
                handle_hotkey,
                1,
                &EVENT_TYPE,
                ptr::from_mut(signal.as_mut()).cast(),
                &mut handler,
            );
            if result != 0 {
                return Err(result);
            }
            // kVK_ANSI_F with cmdKey, shiftKey and optionKey.
            RegisterEventHotKey(
                3,
                (1 << 8) | (1 << 9) | (1 << 11),
                HOTKEY_ID,
                target,
                0,
                &mut hotkey,
            )
        };
        if result != 0 {
            unsafe { RemoveEventHandler(handler) };
            return Err(result);
        }
        Ok(Self {
            hotkey,
            handler,
            _signal: signal,
        })
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        unsafe {
            UnregisterEventHotKey(self.hotkey);
            RemoveEventHandler(self.handler);
        }
    }
}

unsafe extern "C" fn handle_hotkey(_: EventRef, event: EventRef, data: *mut c_void) -> i32 {
    let mut id = HotKeyId {
        signature: 0,
        id: 0,
    };
    let result = unsafe {
        GetEventParameter(
            event,
            u32::from_be_bytes(*b"----"),
            u32::from_be_bytes(*b"hkid"),
            ptr::null_mut(),
            size_of::<HotKeyId>(),
            ptr::null_mut(),
            ptr::from_mut(&mut id).cast(),
        )
    };
    if result != 0 || id != HOTKEY_ID {
        return EVENT_NOT_HANDLED;
    }
    let sender = unsafe { &*data.cast::<UnboundedSender<()>>() };
    let _ = sender.unbounded_send(());
    0
}

#[cfg(test)]
mod tests {
    use super::supported_app;

    #[test]
    fn only_system_screen_sharing_has_a_native_password_target() {
        let path = "/System/Applications/Utilities/Screen Sharing.app";
        assert!(supported_app("com.apple.ScreenSharing", Some(path)));
        assert!(!supported_app("com.apple.Safari", Some(path)));
        assert!(!supported_app(
            "com.apple.ScreenSharing",
            Some("/Applications/Screen Sharing.app")
        ));
        assert!(!supported_app("com.apple.ScreenSharing", None));
    }
}
