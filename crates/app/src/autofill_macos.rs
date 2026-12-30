//! Capture and single-use delivery to the original macOS accessibility element.
use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::{BoundDestination, Destination, WritePermit, checked_write};
use rbw_desktop_core::Secret;

use core_foundation::base::{CFType, CFTypeID, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::{CFString, CFStringRef};
use futures::channel::mpsc::UnboundedSender;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;

type AxRef = CFTypeRef;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateApplication(pid: i32) -> AxRef;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementGetPid(element: AxRef, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(element: AxRef, timeout: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: AxRef,
        name: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementSetAttributeValue(element: AxRef, name: CFStringRef, value: CFTypeRef) -> i32;
    fn AXUIElementIsAttributeSettable(element: AxRef, name: CFStringRef, yes: *mut u8) -> i32;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetError {
    Permission,
    Unsupported,
    Changed,
    Expired,
    Revoked,
    Failed,
}

impl TargetError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Permission => "Autofill needs macOS Accessibility permission.",
            Self::Unsupported => "Focus a supported native password field to use Autofill.",
            Self::Changed => "Autofill cancelled because the target changed.",
            Self::Expired => "Autofill expired. Start again in the target application.",
            Self::Revoked => "Autofill cancelled because the source account changed.",
            Self::Failed => "Autofill could not confirm the result. Check the field.",
        }
    }
}

#[derive(PartialEq, Eq)]
struct Focus<E> {
    process: RunningTarget,
    window: E,
    field: E,
    peer: String,
}

#[derive(PartialEq, Eq)]
struct RunningTarget {
    pid: i32,
    start: u64,
}

struct NativeField(Focus<CFType>);

impl NativeField {
    pub fn capture() -> Result<Self, TargetError> {
        // This preflight only queries the grant and never opens Settings.
        if unsafe { AXIsProcessTrusted() } == 0 {
            return Err(TargetError::Permission);
        }

        let budget = Instant::now() + Duration::from_secs(2);
        let process = running_target().ok_or(TargetError::Unsupported)?;
        let pid = process.pid;
        let app =
            own(unsafe { AXUIElementCreateApplication(pid) }).ok_or(TargetError::Unsupported)?;
        set_timeout(&app).ok_or(TargetError::Unsupported)?;
        let window = element(&app, "AXFocusedWindow").ok_or(TargetError::Unsupported)?;
        let field = element(&app, "AXFocusedUIElement").ok_or(TargetError::Unsupported)?;
        if !is_target(pid, &window, &field, budget) {
            return Err(TargetError::Unsupported);
        }
        let peer = window_peer(&window).ok_or(TargetError::Unsupported)?;
        if !element(&app, "AXFocusedWindow").is_some_and(|active| active == window)
            || !element(&app, "AXFocusedUIElement").is_some_and(|active| active == field)
            || running_target().as_ref() != Some(&process)
            || !peer_unchanged(&peer, window_peer(&window).as_deref())
            || Instant::now() >= budget
        {
            return Err(TargetError::Unsupported);
        }
        Ok(Self(Focus {
            process,
            window,
            field,
            peer,
        }))
    }

    pub fn label(&self) -> String {
        format!("Screen Sharing · {}", self.0.peer)
    }

    fn validate(&self) -> Result<(), TargetError> {
        let fresh = Self::capture().map_err(|error| match error {
            TargetError::Permission => error,
            _ => TargetError::Changed,
        })?;
        validate_focus(&self.0, &fresh.0)
    }
}

// AX element references remain on this thread. App code receives only the
// label and a ticket for that exact capture, so no CF object crosses threads.
type Capture = Option<(Instant, NativeField)>;
type Job<S> = Box<dyn FnOnce(&mut S) + Send>;

struct Worker<S>(mpsc::Sender<Job<S>>);

impl<S: 'static> Worker<S> {
    fn new(initial: impl FnOnce() -> S + Send + 'static) -> std::io::Result<Self> {
        let (send, receive) = mpsc::channel::<Job<S>>();
        thread::Builder::new()
            .name("Fastwarden Autofill Accessibility".into())
            .spawn(move || {
                let mut state = initial();
                while let Ok(job) = receive.recv() {
                    autoreleasepool(|_| job(&mut state));
                }
            })?;
        Ok(Self(send))
    }

    fn enqueue<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut S) -> Result<T, TargetError> + Send + 'static,
    ) -> Result<mpsc::Receiver<Result<T, TargetError>>, TargetError> {
        let (send, receive) = mpsc::sync_channel(1);
        self.0
            .send(Box::new(move |state| {
                let _ = send.send(run(state));
            }))
            .map_err(|_| TargetError::Failed)?;
        Ok(receive)
    }

    fn on_worker<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut S) -> Result<T, TargetError> + Send + 'static,
    ) -> Result<T, TargetError> {
        self.enqueue(run)?.recv().map_err(|_| TargetError::Failed)?
    }
}

pub(super) struct Accessibility(Worker<Capture>);

impl Clone for Accessibility {
    fn clone(&self) -> Self {
        Self(Worker(self.0.0.clone()))
    }
}

impl Accessibility {
    pub(super) fn new() -> std::io::Result<Self> {
        Worker::new(|| None).map(Self)
    }

    /// Waits on the accessibility worker. Call from the background executor.
    pub(super) fn capture(&self, expires: Instant) -> Result<NativeTarget, TargetError> {
        let label = self.0.on_worker(move |state| {
            *state = None;
            let target = NativeField::capture()?;
            let label = target.label();
            *state = Some((expires, target));
            Ok(label)
        })?;
        Ok(NativeTarget {
            accessibility: self.clone(),
            expires,
            label,
        })
    }
}

pub(super) struct NativeTarget {
    accessibility: Accessibility,
    expires: Instant,
    label: String,
}

impl NativeTarget {
    pub(super) fn label(&self) -> &str {
        &self.label
    }

    fn on_capture<T: Send + 'static>(
        &self,
        run: impl FnOnce(&NativeField) -> Result<T, TargetError> + Send + 'static,
    ) -> Result<T, TargetError> {
        let expires = self.expires;
        self.accessibility.0.on_worker(move |state| {
            let (ticket, target) = state.as_ref().ok_or(TargetError::Changed)?;
            if *ticket == expires {
                run(target)
            } else {
                Err(TargetError::Changed)
            }
        })
    }
}

impl Drop for NativeTarget {
    fn drop(&mut self) {
        let expires = self.expires;
        let _ = self.accessibility.0.enqueue(move |state| {
            if state.as_ref().is_some_and(|(ticket, _)| *ticket == expires) {
                *state = None;
            }
            Ok(())
        });
    }
}

impl Destination for NativeTarget {
    fn validate(&self) -> Result<(), TargetError> {
        self.on_capture(NativeField::validate)
    }
}

impl BoundDestination for NativeTarget {
    fn deliver(
        &self,
        password: Secret,
        expires: Instant,
        permit: WritePermit,
        now: impl Fn() -> Instant + Send + 'static,
    ) -> Result<(), TargetError> {
        if self.expires != expires {
            return Err(TargetError::Changed);
        }
        self.on_capture(move |target| {
            let name = CFString::new("AXValue");
            checked_write(
                expires,
                &permit,
                &now,
                || target.validate(),
                || {
                    let saved = &target.0;
                    if !is_target(saved.process.pid, &saved.window, &saved.field, expires)
                        || !peer_unchanged(&saved.peer, window_peer(&saved.window).as_deref())
                        || !attribute_true(&saved.field, "AXFocused")
                        || running_target().as_ref() != Some(&saved.process)
                    {
                        return Err(TargetError::Changed);
                    }
                    if unsafe { AXIsProcessTrusted() } == 0 {
                        return Err(TargetError::Permission);
                    }
                    let value = CFString::new(password.expose());
                    // AX binds the setter to this retained element, not to the
                    // VNC peer or focus atomically. Never redirect a write,
                    // retry a possibly completed write, or submit the dialog.
                    saved.set_once(expires, &permit, &now, |field| unsafe {
                        AXUIElementSetAttributeValue(
                            field.as_CFTypeRef(),
                            name.as_concrete_TypeRef(),
                            value.as_CFTypeRef(),
                        )
                    })
                },
            )
        })
    }
}

impl<E> Focus<E> {
    fn set_once(
        &self,
        expires: Instant,
        permit: &WritePermit,
        now: impl FnOnce() -> Instant,
        set_value: impl FnOnce(&E) -> i32,
    ) -> Result<(), TargetError> {
        let _grant = permit.claim(expires, now)?;
        match set_value(&self.field) {
            0 => Ok(()),
            _ => Err(TargetError::Failed),
        }
    }
}

fn validate_focus<E: PartialEq>(saved: &Focus<E>, fresh: &Focus<E>) -> Result<(), TargetError> {
    (saved == fresh).then_some(()).ok_or(TargetError::Changed)
}

fn running_target() -> Option<RunningTarget> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let bundle = app.bundleIdentifier()?.to_string();
    let path = app.bundleURL()?.path()?.to_string();
    // AX roles do not authenticate browser origins. Require a known system
    // app in its sealed system location, as well as native AX ancestry.
    if !supported_app(&bundle, Some(&path)) {
        return None;
    }
    let pid = app.processIdentifier();
    let launch = app.launchDate()?.timeIntervalSinceReferenceDate();
    if pid <= 0 || !launch.is_finite() || launch <= 0.0 {
        return None;
    }
    Some(RunningTarget {
        pid,
        start: launch.to_bits(),
    })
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
    let value = own(value);
    (result == 0).then_some(value).flatten()
}

fn element(parent: &CFType, name: &str) -> Option<CFType> {
    let element = attribute(parent, name)?;
    if element.type_of() != unsafe { AXUIElementGetTypeID() } {
        return None;
    }
    set_timeout(&element)?;
    Some(element)
}

fn set_timeout(element: &CFType) -> Option<()> {
    // Limit each request to an application that may be unresponsive.
    (unsafe { AXUIElementSetMessagingTimeout(element.as_CFTypeRef(), 0.15) } == 0).then_some(())
}

fn bounded_string(element: &CFType, name: &str, max_chars: isize) -> Option<String> {
    let value = attribute(element, name)?.downcast::<CFString>()?;
    (value.char_len() <= max_chars).then(|| value.to_string())
}

fn peer_unchanged(expected: &str, observed: Option<&str>) -> bool {
    observed == Some(expected)
}

fn window_peer(window: &CFType) -> Option<String> {
    let document = bounded_string(window, "AXDocument", 270)?;
    let title = bounded_string(window, "AXTitle", 512)?;
    visible_peer(&document, &title)
}

fn visible_peer(document: &str, title: &str) -> Option<String> {
    // The sealed native app must report a document URL and show the same
    // host in its window title. Missing or generic connection context is
    // not enough, as the same field might be reused for a different host.
    let authority = document.strip_prefix("vnc://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let document_names_port = authority.contains(':');
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, parse_port(port)?),
        None => (authority, 5900),
    };
    if host.len() > 253
        || !host.split('.').all(|label| {
            let bytes = label.as_bytes();
            bytes.len() <= 63
                && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
                && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
                && bytes
                    .iter()
                    .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    // Do not accept a matching token embedded in a second address or a
    // title naming multiple hosts. Unknown/localized formats fail closed.
    let visible = title.strip_prefix("Connect to ").unwrap_or(title);
    let (label, visible_port) = match visible.split_once(':') {
        Some((label, number)) => (label, Some(parse_port(number)?)),
        None => (visible, None),
    };
    if !label.eq_ignore_ascii_case(host)
        || (document_names_port && visible_port.is_none())
        || visible_port.is_some_and(|number| number != port)
    {
        return None;
    }
    Some(format!("{}:{port}", host.to_ascii_lowercase()))
}

fn parse_port(port: &str) -> Option<u16> {
    if port.starts_with('0') || port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|&port| port != 0)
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

fn is_target(pid: i32, window: &CFType, field: &CFType, budget: Instant) -> bool {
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
        && native_ancestry(pid, window, field, budget)
        && Instant::now() < budget
        && (unsafe {
            AXUIElementIsAttributeSettable(
                field.as_CFTypeRef(),
                name.as_concrete_TypeRef(),
                &mut settable,
            )
        }) == 0
        && settable != 0
}

fn native_ancestry(pid: i32, window: &CFType, field: &CFType, budget: Instant) -> bool {
    let mut current = field.clone();
    for _ in 0..12 {
        if Instant::now() >= budget {
            return false;
        }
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
    fn GetCurrentEventTime() -> f64;
    fn GetEventTime(event: EventRef) -> f64;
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
    _signal: Box<UnboundedSender<Instant>>,
}

impl Hotkey {
    pub fn register(sender: UnboundedSender<Instant>) -> Result<Self, i32> {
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
                1, // kEventHotKeyExclusive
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
    // A release can sit in Carbon's queue while the confirmation is open.
    // Use its occurrence time, not the later callback time, for consent.
    let now = Instant::now();
    let age = unsafe { GetCurrentEventTime() - GetEventTime(event) };
    if let Ok(age) = Duration::try_from_secs_f64(age)
        && let Some(released) = now.checked_sub(age)
    {
        let sender = unsafe { &*data.cast::<UnboundedSender<Instant>>() };
        let _ = sender.unbounded_send(released);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::{
        Focus, RunningTarget, TargetError, Worker, peer_unchanged, supported_app, validate_focus,
        visible_peer,
    };
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use rbw_desktop_core::{Backend, FakeBackend};

    use super::super::{WritePermit, checked_write};

    fn fixture(pid: i32, start: u64, window: u16, field: u16) -> Focus<u16> {
        Focus {
            process: RunningTarget { pid, start },
            window,
            field,
            peer: "synthetic.test:5900".into(),
        }
    }

    #[test]
    fn rejects_changed_app_process_window_field_or_peer() {
        let saved = fixture(10, 20, 30, 40);
        assert_eq!(validate_focus(&saved, &fixture(10, 20, 30, 40)), Ok(()));
        let mut other_peer = fixture(10, 20, 30, 40);
        other_peer.peer = "other.test:5900".into();
        for other in [
            fixture(11, 20, 30, 40),
            fixture(10, 21, 30, 40),
            fixture(10, 20, 31, 40),
            fixture(10, 20, 30, 41),
            other_peer,
        ] {
            assert_eq!(validate_focus(&saved, &other), Err(TargetError::Changed));
        }
    }

    #[test]
    fn only_the_retained_field_is_written_and_an_ax_error_is_not_retried() {
        let saved = fixture(10, 20, 30, 40);
        let fresh = fixture(10, 20, 30, 40);
        let permit = WritePermit::default();
        let expires = Instant::now() + Duration::from_secs(5);
        let mut attempts = 0;
        let result = checked_write(
            expires,
            &permit,
            Instant::now,
            || validate_focus(&saved, &fresh),
            || {
                saved.set_once(expires, &permit, Instant::now, |field| {
                    assert!(std::ptr::eq(field, &saved.field));
                    assert!(!std::ptr::eq(field, &fresh.field));
                    attempts += 1;
                    -1
                })
            },
        );
        assert_eq!(result, Err(TargetError::Failed));
        assert_eq!(attempts, 1);
        assert_eq!(
            saved.set_once(expires, &permit, Instant::now, |_| panic!("retry")),
            Err(TargetError::Failed)
        );
    }

    #[test]
    fn a_slow_worker_allows_source_revocation_before_writing() {
        let worker = Worker::new(|| ()).unwrap();
        let backend = FakeBackend::new();
        let accounts = backend.accounts().unwrap();
        let permit = WritePermit::default();
        let job_permit = permit.clone();
        let (entered, waiting) = mpsc::sync_channel(0);
        let (resume, blocked) = mpsc::sync_channel(0);
        let result = worker
            .enqueue(move |_| {
                checked_write(
                    Instant::now() + Duration::from_secs(5),
                    &job_permit,
                    Instant::now,
                    || {
                        entered.send(()).map_err(|_| TargetError::Failed)?;
                        blocked
                            .recv_timeout(Duration::from_secs(5))
                            .map_err(|_| TargetError::Failed)
                    },
                    || panic!("a revoked permit must not write"),
                )
            })
            .unwrap();

        // The worker is blocked in validation. The caller still observes a
        // source lock and revokes before the worker is allowed to continue.
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(permit.revoke_for(&accounts[0].id, &accounts[1].id).is_none());
        assert!(
            permit
                .check(Instant::now() + Duration::from_secs(5), Instant::now())
                .is_ok()
        );
        assert!(permit.revoke_for(&accounts[0].id, &accounts[0].id).is_some());
        resume.send(()).unwrap();
        assert_eq!(
            result.recv_timeout(Duration::from_secs(5)).unwrap(),
            Err(TargetError::Revoked),
        );
    }

    #[test]
    fn revocation_after_preliminary_check_wins_before_the_write_claim() {
        let worker = Worker::new(|| ()).unwrap();
        let permit = WritePermit::default();
        let job_permit = permit.clone();
        let (reached_write, waiting) = mpsc::sync_channel(0);
        let (resume, interrupted) = mpsc::sync_channel(0);
        let result = worker
            .enqueue(move |_| {
                let expires = Instant::now() + Duration::from_secs(5);
                checked_write(
                    expires,
                    &job_permit,
                    Instant::now,
                    || Ok(()),
                    || {
                        reached_write.send(()).map_err(|_| TargetError::Failed)?;
                        interrupted
                            .recv_timeout(Duration::from_secs(5))
                            .map_err(|_| TargetError::Failed)?;
                        let _grant = job_permit.claim(expires, Instant::now)?;
                        panic!("a successfully revoked handoff must not write");
                    },
                )
            })
            .unwrap();
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        permit.revoke();
        resume.send(()).unwrap();
        assert_eq!(
            result.recv_timeout(Duration::from_secs(5)).unwrap(),
            Err(TargetError::Revoked),
        );
    }

    #[test]
    fn a_source_lock_waits_for_an_already_started_write() {
        use rbw_desktop_core::LockState;
        use std::{sync::Arc, thread};

        let backend = Arc::new(FakeBackend::new());
        let id = backend.accounts().unwrap()[0].id.clone();
        backend.unlock_now(&id);
        let worker = Worker::new(|| ()).unwrap();
        let permit = WritePermit::default();
        let job_permit = permit.clone();
        let (claimed, waiting) = mpsc::sync_channel(0);
        let (resume, writing) = mpsc::sync_channel(0);
        let write = worker
            .enqueue(move |_| {
                let expires = Instant::now() + Duration::from_secs(5);
                let _grant = job_permit.claim(expires, Instant::now)?;
                claimed.send(()).map_err(|_| TargetError::Failed)?;
                writing
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|_| TargetError::Failed)
            })
            .unwrap();
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();

        // The UI can request lock while the already-dispatched write is in
        // progress. Only its backend task waits for the write to finish.
        permit.revoke();
        let (started, backend_started) = mpsc::sync_channel(0);
        let (backend_locked, locked) = mpsc::sync_channel(1);
        let locking = {
            let backend = backend.clone();
            let id = id.clone();
            thread::spawn(move || {
                started.send(()).unwrap();
                permit.wait_for_started_write();
                backend.lock(&id).unwrap();
                backend_locked.send(()).unwrap();
            })
        };
        backend_started
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert!(matches!(locked.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(backend.account(&id).unwrap().state, LockState::Unlocked);
        resume.send(()).unwrap();
        assert_eq!(write.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(()));
        locked.recv_timeout(Duration::from_secs(5)).unwrap();
        locking.join().unwrap();
        assert_eq!(backend.account(&id).unwrap().state, LockState::Locked);
    }

    #[test]
    fn rejects_a_changed_peer_even_if_focus_references_are_the_same() {
        let saved = fixture(10, 20, 30, 40);
        let recaptured = fixture(10, 20, 30, 40);
        assert!(validate_focus(&saved, &recaptured).is_ok());
        assert!(!peer_unchanged(&saved.peer, Some("replaced.test:5900")));
        assert!(!peer_unchanged(&saved.peer, None));
        assert!(peer_unchanged(&saved.peer, Some(&recaptured.peer)));
    }

    #[test]
    fn peer_must_match_document_and_visible_title() {
        let title = "Connect to Synthetic.TEST";
        assert_eq!(
            visible_peer("vnc://synthetic.test/", title).as_deref(),
            Some("synthetic.test:5900"),
        );
        for title in [
            "Connect to synthetic.test",
            "Connect to synthetic.test:5902",
            "Connect to synthetic.test:abc",
            "Connect to synthetic.test:5901, synthetic.test:5902",
        ] {
            assert!(visible_peer("vnc://synthetic.test:5901", title).is_none());
        }
        assert_eq!(
            visible_peer(
                "vnc://synthetic.test:5901",
                "Connect to synthetic.test:5901"
            )
            .as_deref(),
            Some("synthetic.test:5901"),
        );
        for document in [
            "",
            "https://synthetic.test",
            "vnc://synthetic.test/a",
            "vnc://synthetic.test?b",
            "vnc://synthetic.test:0",
            "vnc://synthetic.test:65536",
            "vnc://synthetic.test.evil",
            "vnc://synthetic.test@other.test",
            "vnc://synthetic.test#other.test",
        ] {
            assert!(visible_peer(document, title).is_none());
        }
        for title in [
            "Screen Sharing",
            "other.test",
            "not-synthetic.test",
            "synthetic.test.example",
            "synthetic.test@other.test",
            "Connect to synthetic.test, other.test",
            "synthetic.test:05900",
            "synthetic.test/other.test",
        ] {
            assert!(visible_peer("vnc://synthetic.test", title).is_none());
        }
    }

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
