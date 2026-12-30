use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{FILETIME, HWND};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Controls::EM_GETPASSWORDCHAR;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ES_MULTILINE, ES_PASSWORD, ES_READONLY, GA_ROOT, GUI_INMENUMODE, GUI_INMOVESIZE, GUITHREADINFO,
    GWL_STYLE, GetAncestor, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetWindowLongW,
    GetWindowThreadProcessId, IsIconic, IsWindowUnicode, IsWindowVisible, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW, SetForegroundWindow, WM_SETTEXT,
};

use super::Field;

fn owner(window: HWND) -> Option<(u32, u32)> {
    let mut pid = 0;
    // SAFETY: Win32 validates the handle and writes one process id.
    let thread = unsafe { GetWindowThreadProcessId(window, &mut pid) };
    (thread != 0 && pid != 0).then_some((thread, pid))
}

fn process_identity(pid: u32) -> Option<(String, u64)> {
    // SAFETY: OpenProcess returns a new owned handle or null. All output
    // pointers below point at initialized storage of the requested size.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let process = OwnedHandle::from_raw_handle(handle);
        let mut path = [0; 1024];
        let mut len = path.len() as u32;
        let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
        if QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut len) == 0
            || GetProcessTimes(
                process.as_raw_handle(),
                &mut start,
                &mut end,
                &mut kernel,
                &mut user,
            ) == 0
        {
            return None;
        }
        let image = String::from_utf16(&path[..len as usize]).ok()?;
        let name = image.rsplit('\\').next()?;
        // Never present a clipped or direction-overridden process name.
        if name.is_empty()
            || name.len() > 28
            || !name.chars().all(|c| c.is_ascii_graphic() || c == ' ')
        {
            return None;
        }
        Some((
            image,
            (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime),
        ))
    }
}

fn focus(window: HWND, thread: u32) -> Option<HWND> {
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: gui has the size declared in cbSize.
    unsafe {
        (GetGUIThreadInfo(thread, &mut gui) != 0
            && gui.hwndActive == window
            && !gui.hwndFocus.is_null()
            && gui.flags & (GUI_INMENUMODE | GUI_INMOVESIZE) == 0)
            .then_some(gui.hwndFocus)
    }
}

pub(super) fn foreground() -> Option<Field> {
    // SAFETY: Win32 validates the window handles; class is a writable
    // UTF-16 buffer and no text is read from the control.
    unsafe {
        let window = GetForegroundWindow();
        let (thread, process) = owner(window)?;
        if process == std::process::id() || IsIconic(window) != 0 {
            return None;
        }
        let control = focus(window, thread)?;
        let mut class = [0; 32];
        let len = GetClassNameW(control, class.as_mut_ptr(), class.len() as i32);
        if len != 4
            || !String::from_utf16(&class[..4])
                .ok()?
                .eq_ignore_ascii_case("Edit")
            || GetAncestor(control, GA_ROOT) != window
            || owner(control)? != (thread, process)
            || IsWindowVisible(control) == 0
            || IsWindowEnabled(control) == 0
            || IsWindowUnicode(control) == 0
        {
            return None;
        }
        let (image, created) = process_identity(process)?;
        let mut mask = 0;
        if SendMessageTimeoutW(
            control,
            EM_GETPASSWORDCHAR,
            0,
            0,
            FLAGS,
            TIMEOUT_MS,
            &mut mask,
        ) == 0
            || mask == 0
            || GetWindowLongW(control, GWL_STYLE) & (ES_PASSWORD | ES_READONLY | ES_MULTILINE)
                != ES_PASSWORD
            || owner(control)? != (thread, process)
            || focus(window, thread)? != control
            || GetForegroundWindow() != window
        {
            return None;
        }
        Some(Field {
            window: window as isize,
            control: control as isize,
            thread,
            process,
            created,
            image,
        })
    }
}

pub(super) fn restore(field: &Field) -> Option<Field> {
    let window = field.window as HWND;
    // SAFETY: no data is sent on activation. Recheck the actual foreground
    // and field after activation, which can run arbitrary target code.
    unsafe {
        if owner(GetForegroundWindow())?.1 != std::process::id()
            || owner(window)? != (field.thread, field.process)
            || SetForegroundWindow(window) == 0
        {
            return None;
        }
    }
    foreground()
}

const FLAGS: u32 = SMTO_BLOCK | SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT;
const TIMEOUT_MS: u32 = 150;

pub(super) fn replace(control: isize, text: &[u16]) -> bool {
    let mut result = 0;
    // SAFETY: WM_SETTEXT is marshalled by Windows across processes. The
    // terminated buffer lives through the call. Never retry a timeout.
    unsafe {
        SendMessageTimeoutW(
            control as HWND,
            WM_SETTEXT,
            0,
            text.as_ptr() as isize,
            FLAGS,
            TIMEOUT_MS,
            &mut result,
        ) != 0
            && result != 0
    }
}
