//! One copy of the app at a time: launching it again brings forward the
//! one that runs, through a socket in the session folder, which only this
//! user can reach. Windows has a port on this computer instead, its number
//! in that folder with a secret that a launch must send: any other user can
//! reach the port, not the folder. A lock file says which copy runs, so that two launches
//! at once can't both start. The demo runs beside it.

use std::fs::{File, TryLockError};
use std::io::Write as _;
#[cfg(windows)]
use std::net::TcpListener as Listener;
#[cfg(unix)]
use std::os::unix::net::UnixListener as Listener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::StreamExt as _;
use gpui::{App, Global};

use crate::window;

/// What a launch found.
pub enum Claim {
    /// This is the copy that runs.
    First(Instance),
    /// Another copy runs and was asked to show its window.
    HandedOver,
    /// No other copy could be reached, nor this one made reachable.
    Alone,
}

pub struct Instance {
    lock: File,
    listener: Listener,
    /// What a launch sends to be let in.
    hello: String,
    socket: PathBuf,
}

/// The lock, held for as long as the app runs.
struct Running(#[expect(dead_code, reason = "held, not read")] File);

impl Global for Running {}

/// How long a launch waits for a copy that is starting to listen.
const STARTING: Duration = Duration::from_secs(2);

/// Becomes the copy that runs, or asks the one that runs to show itself.
pub fn claim() -> Claim {
    let Ok(dir) = rbw_desktop_core::session_dir() else {
        return Claim::Alone;
    };
    let socket = dir.join("instance");
    // not truncated: the copy that runs has it locked
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("instance.lock"));
    let lock = match lock {
        Ok(lock) => lock,
        Err(error) => {
            log::warn!("the instance lock: {error}");
            return Claim::Alone;
        }
    };
    match lock.try_lock() {
        Ok(()) => {
            // A copy that ended without cleaning up left its socket.
            std::fs::remove_file(&socket).ok();
            match bind(&socket) {
                Ok((listener, hello)) => Claim::First(Instance {
                    lock,
                    listener,
                    hello,
                    socket,
                }),
                Err(error) => {
                    log::warn!("listening on {}: {error}", socket.display());
                    Claim::Alone
                }
            }
        }
        // Another copy runs, or is starting and listens soon.
        Err(TryLockError::WouldBlock) => {
            let step = Duration::from_millis(100);
            for _ in 0..STARTING.as_millis() / step.as_millis() {
                if connect(&socket)
                    .and_then(|(mut stream, hello)| {
                        stream.write_all(format!("{hello}\n").as_bytes())
                    })
                    .is_ok()
                {
                    return Claim::HandedOver;
                }
                std::thread::sleep(step);
            }
            Claim::Alone
        }
        Err(TryLockError::Error(error)) => {
            log::warn!("the instance lock: {error}");
            Claim::Alone
        }
    }
}

#[cfg(unix)]
fn bind(socket: &Path) -> std::io::Result<(Listener, String)> {
    Ok((Listener::bind(socket)?, "show".into()))
}

#[cfg(unix)]
fn connect(socket: &Path) -> std::io::Result<(std::os::unix::net::UnixStream, String)> {
    Ok((
        std::os::unix::net::UnixStream::connect(socket)?,
        "show".into(),
    ))
}

#[cfg(windows)]
fn bind(socket: &Path) -> std::io::Result<(Listener, String)> {
    use std::hash::{BuildHasher as _, RandomState};
    let listener = Listener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    // RandomState is seeded from the system's random numbers
    let secret = format!(
        "{:016x}{:016x}",
        RandomState::new().hash_one(0),
        RandomState::new().hash_one(1)
    );
    let port = listener.local_addr()?.port();
    std::fs::write(socket, format!("{port} {secret}"))?;
    Ok((listener, secret))
}

#[cfg(windows)]
fn connect(socket: &Path) -> std::io::Result<(std::net::TcpStream, String)> {
    let found = std::fs::read_to_string(socket)?;
    let (port, secret) = found
        .split_once(' ')
        .ok_or_else(|| std::io::Error::other("no secret"))?;
    let port: u16 = port.parse().map_err(std::io::Error::other)?;
    let stream = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))?;
    Ok((stream, secret.to_owned()))
}

/// Whether a launch sent what lets it in, within a moment.
fn greets(stream: impl std::io::Read, hello: &str) -> bool {
    use std::io::Read as _;
    let mut line = Vec::new();
    stream
        .take(hello.len() as u64 + 1)
        .read_to_end(&mut line)
        .is_ok()
        && line.strip_suffix(b"\n") == Some(hello.as_bytes())
}

/// Shows the main window each time the app is launched again, and removes
/// the socket when the app quits.
pub fn listen(instance: Instance, cx: &mut App) {
    let Instance {
        lock,
        listener,
        hello,
        socket,
    } = instance;
    cx.set_global(Running(lock));
    // one launch waiting is enough: more would only show the window again
    let (mut launched, mut launches) = futures::channel::mpsc::channel(0);
    let accepting = std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                stream.set_read_timeout(Some(STARTING)).ok();
                if greets(&stream, &hello)
                    && launched
                        .try_send(())
                        .is_err_and(|full| full.is_disconnected())
                {
                    break;
                }
            }
        });
    if let Err(error) = accepting {
        log::warn!("listening for launches: {error}");
        return;
    }
    cx.on_app_quit(move |_| {
        std::fs::remove_file(&socket).ok();
        async {}
    })
    .detach();
    cx.spawn(async move |cx| {
        while launches.next().await.is_some() {
            cx.update(|cx| {
                window::with_main_window(cx, |_, _, _| {});
                cx.activate(true);
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::greets;

    #[test]
    fn only_the_secret_lets_a_launch_in() {
        assert!(greets(&b"abc\n"[..], "abc"));
        assert!(!greets(&b"abd\n"[..], "abc"));
        assert!(!greets(&b"abc"[..], "abc"));
        assert!(!greets(&b"abcabc\n"[..], "abc"));
    }
}
