//! Running `rbw`: one short process per call, for one profile, with
//! secrets on stdin and errors as JSON on stderr.

use std::ffi::OsStr;
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::{AccountId, Error, REQUIRED_RBW, Result, TwoStepMethod};

/// Overrides where to find `rbw`: the path of the binary.
pub const RBW_ENV: &str = "RBW_DESKTOP_RBW";

/// How long a call may take: local calls answer in milliseconds, but the
/// first one may start the agent, and calls that reach the server wait for
/// it.
#[derive(Clone, Copy)]
pub enum Wait {
    Local,
    Network,
}

impl Wait {
    fn limit(self) -> Duration {
        match self {
            Self::Local => Duration::from_secs(30),
            Self::Network => Duration::from_secs(120),
        }
    }
}

/// Where the packages put the `rbw` and `rbw-agent` that come with the app,
/// from the folder above the one of its executable: the bundle's
/// `Contents/Helpers` on macOS, `libexec/rbw-desktop` beside `bin`
/// elsewhere. Neither is on `PATH`; the command line tool links the
/// terminal's `rbw` to this one.
pub(super) const BUNDLED: &str = if cfg!(target_os = "macos") {
    "Helpers"
} else {
    "libexec/rbw-desktop"
};

/// The program's file name.
pub(super) const RBW: &str = if cfg!(windows) { "rbw.exe" } else { "rbw" };

pub struct Rbw {
    path: PathBuf,
    /// Whether it is the one bundled with the app.
    bundled: bool,
    /// What `rbw --version` printed, once asked.
    version: OnceLock<Version>,
}

impl Rbw {
    /// The `rbw` the app runs: the one in `RBW_DESKTOP_RBW`, else the one
    /// bundled with it. Only a build without one, such as one run from
    /// source, runs the one on `PATH`. Each must be recent enough.
    pub fn find() -> Result<Self> {
        if let Some(path) = std::env::var_os(RBW_ENV).filter(|path| !path.is_empty()) {
            return Self::checked(PathBuf::from(path), false);
        }
        if let Some(path) = bundled() {
            return Self::checked(path, true);
        }
        let path = std::env::var_os("PATH")
            .and_then(|path| {
                std::env::split_paths(&path)
                    .map(|dir| dir.join(RBW))
                    .find(|path| path.is_file())
            })
            .ok_or(Error::RbwNotFound)?;
        Self::checked(path, false)
    }

    fn checked(path: PathBuf, bundled: bool) -> Result<Self> {
        let rbw = Self {
            path,
            bundled,
            version: OnceLock::new(),
        };
        let version = rbw.version()?;
        if version.is_enough() {
            Ok(rbw)
        } else {
            Err(Error::RbwTooOld {
                found: version.text.clone(),
                required: REQUIRED_RBW.to_string(),
            })
        }
    }

    /// An `rbw` that may not be recent enough, or not rbw-ng at all, to ask
    /// its version.
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            bundled: false,
            version: OnceLock::new(),
        }
    }

    /// The app's own `rbw`: the bundled one, when the app runs it.
    pub fn own(&self) -> Option<&Path> {
        self.bundled.then_some(self.path.as_path())
    }

    /// Whether `rbw` is somewhere that goes away: in an app on a disk
    /// image, or one that macOS runs from a temporary copy because it was
    /// opened where it was downloaded (App Translocation). A service or a
    /// link set up with it would run nothing once the image is ejected or
    /// the Mac restarts.
    pub fn is_transient(&self) -> bool {
        cfg!(target_os = "macos") && transient(&self.path)
    }

    /// The version `rbw --version` prints, asked once: the program at the
    /// path doesn't change while the app runs it.
    pub fn version(&self) -> Result<&Version> {
        if let Some(version) = self.version.get() {
            return Ok(version);
        }
        let output = self.run(None, &["--version"], None, Wait::Local)?;
        let version = Version::of(&String::from_utf8_lossy(&output));
        Ok(self.version.get_or_init(|| version))
    }

    /// Runs `rbw` for a profile and returns its output, or how it failed.
    pub fn run<S: AsRef<OsStr>>(
        &self,
        profile: Option<&AccountId>,
        args: &[S],
        stdin: Option<&[u8]>,
        wait: Wait,
    ) -> Result<Zeroizing<Vec<u8>>, Failure> {
        self.run_with_env(profile, args, stdin, &[], wait)
    }

    /// Runs `rbw` with more variables in its environment, for secrets that
    /// it reads from there.
    pub fn run_with_env<S: AsRef<OsStr>>(
        &self,
        profile: Option<&AccountId>,
        args: &[S],
        stdin: Option<&[u8]>,
        env: &[(&str, &str)],
        wait: Wait,
    ) -> Result<Zeroizing<Vec<u8>>, Failure> {
        self.run_within(profile, args, stdin, env, wait.limit())
    }

    fn run_within<S: AsRef<OsStr>>(
        &self,
        profile: Option<&AccountId>,
        args: &[S],
        stdin: Option<&[u8]>,
        env: &[(&str, &str)],
        limit: Duration,
    ) -> Result<Zeroizing<Vec<u8>>, Failure> {
        let mut command = Command::new(&self.path);
        // rbw is a console program: without this, Windows opens a console
        // window for every call
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        command
            .args(args)
            // one of ours, if any, not the person's
            .env_remove("RBW_SESSION")
            .envs(env.iter().copied())
            .env("RBW_NONINTERACTIVE", "1")
            .env("RBW_ERROR_FORMAT", "json")
            // rbw starts the rbw-agent beside it, which must be its own
            .env_remove("RBW_AGENT")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match profile.filter(|profile| !profile.is_default()) {
            Some(profile) => command.env("RBW_PROFILE", profile.profile()),
            None => command.env_remove("RBW_PROFILE"),
        };
        // from the start: a stalled rbw may not even read its input
        let deadline = Instant::now() + limit;
        let mut child = command.spawn().map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Error::RbwNotFound,
            _ => Error::Other(format!("can't run {}: {error}", self.path.display())),
        })?;
        let (input_pipe, output_pipe, error_pipe) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());

        // Threads of their own, not scoped: a program rbw started may keep
        // its pipes open after it ends or is killed, and nothing may wait
        // for them past the deadline. They end once the pipes close.
        let stdout = read_in_thread(output_pipe);
        let stderr = read_in_thread(error_pipe);
        if let (Some(input), Some(mut pipe)) = (stdin, input_pipe) {
            let input = Zeroizing::new(input.to_vec());
            // a failed write shows as rbw's own error about its input
            std::thread::spawn(move || pipe.write_all(&input));
        }

        let mut pause = Duration::from_millis(1);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Timeout.into());
                }
                Ok(None) => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(20));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Other(format!("can't wait for rbw: {error}")).into());
                }
            }
        };
        let stdout = collect(&stdout, deadline)?;
        let stderr = collect(&stderr, deadline)?;
        if status.success() {
            Ok(stdout)
        } else {
            Err(failure(&String::from_utf8_lossy(&stderr)))
        }
    }

    /// Runs `rbw` and parses its JSON output.
    pub fn json<T: serde::de::DeserializeOwned, S: AsRef<OsStr>>(
        &self,
        profile: Option<&AccountId>,
        args: &[S],
        stdin: Option<&[u8]>,
        wait: Wait,
    ) -> Result<T> {
        let output = self.run(profile, args, stdin, wait)?;
        serde_json::from_slice(&output)
            .map_err(|error| Error::Other(format!("rbw answered with unexpected JSON: {error}")))
    }
}

/// Reads a pipe to its end in a thread, for [`collect`].
fn read_in_thread(pipe: Option<impl Read + Send + 'static>) -> Receiver<Zeroizing<Vec<u8>>> {
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || send.send(read_all(pipe)));
    receive
}

/// What a pipe's thread read, once the pipe closed; a timeout if it is
/// still open at the deadline.
fn collect(
    output: &Receiver<Zeroizing<Vec<u8>>>,
    deadline: Instant,
) -> Result<Zeroizing<Vec<u8>>, Failure> {
    match output.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(output) => Ok(output),
        Err(RecvTimeoutError::Timeout) => Err(Error::Timeout.into()),
        // the thread panicked: nothing was read
        Err(RecvTimeoutError::Disconnected) => Ok(Zeroizing::default()),
    }
}

/// Room for an item with its secrets, so that the buffer rarely grows.
const OUTPUT_CAPACITY: usize = 64 * 1024;

fn read_all(pipe: Option<impl Read>) -> Zeroizing<Vec<u8>> {
    let mut output = Zeroizing::new(Vec::with_capacity(OUTPUT_CAPACITY));
    let Some(mut pipe) = pipe else {
        return output;
    };
    let mut chunk = Zeroizing::new([0_u8; 8 * 1024]);
    loop {
        let read = match pipe.read(&mut chunk[..]) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        // grown by hand, never by the vector itself, which would leave the
        // old buffer with its secrets in freed memory: this one is zeroed
        // as it drops
        if output.len() + read > output.capacity() {
            let capacity = (output.capacity() * 2).max(output.len() + read);
            let mut grown = Zeroizing::new(Vec::with_capacity(capacity));
            grown.extend_from_slice(&output);
            output = grown;
        }
        output.extend_from_slice(&chunk[..read]);
    }
    output
}

/// The `rbw` bundled with this program, if it has one. Resolved: a link to
/// the executable, such as one in a folder on `PATH`, leads to where the
/// app was unpacked.
fn bundled() -> Option<PathBuf> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()?;
    // the Windows package is one folder, with rbw beside the app
    let folder = if cfg!(windows) {
        exe.parent()?.to_path_buf()
    } else {
        exe.parent()?.parent()?.join(BUNDLED)
    };
    Some(folder.join(RBW)).filter(|path| path.is_file())
}

/// Whether `rbw` sits where the packages put the app's: in this app, or in
/// a copy of it somewhere else.
pub fn in_an_app(rbw: &Path) -> bool {
    rbw.ends_with(Path::new(BUNDLED).join("rbw"))
}

fn transient(path: &Path) -> bool {
    path.starts_with("/Volumes")
        || path
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation")
}

/// An `rbw --version`.
#[derive(Clone, Debug)]
pub struct Version {
    /// rbw-ng's version number, or the whole text for another program, such
    /// as the original rbw.
    pub text: String,
    // None for another program than rbw-ng
    numbers: Option<[u64; 3]>,
}

impl Version {
    fn of(output: &str) -> Self {
        let line = output.trim();
        let numbers = line
            .strip_prefix("rbw-ng ")
            .and_then(|version| numbers(version.trim()));
        Self {
            text: match numbers {
                Some(_) => line["rbw-ng ".len()..].trim().to_string(),
                None => line.to_string(),
            },
            numbers,
        }
    }

    fn is_enough(&self) -> bool {
        self.numbers
            .is_some_and(|numbers| Some(numbers) >= self::numbers(REQUIRED_RBW))
    }

    /// rbw-ng's version number; `None` for another program.
    pub fn rbw_ng(&self) -> Option<&str> {
        self.numbers.map(|_| self.text.as_str())
    }

    /// Whether both are the same release of rbw-ng, whose agent protocol
    /// version comes from the release's numbers: their agents are the same
    /// to either.
    pub fn same_release(&self, other: &Self) -> bool {
        self.numbers.is_some() && self.numbers == other.numbers
    }
}

// The major, minor and patch numbers, without a pre-release or build part.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|part| part.parse().ok());
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

/// How a call failed: the error, and rbw's code for it when it gave one.
#[derive(Debug)]
pub struct Failure {
    pub code: Option<String>,
    pub error: Error,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self { code: None, error }
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        failure.error
    }
}

#[derive(serde::Deserialize)]
struct JsonError {
    code: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    methods: Vec<u8>,
}

/// How a call failed, from the JSON line `RBW_ERROR_FORMAT=json` prints.
fn failure(stderr: &str) -> Failure {
    let Some(error) = stderr
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<JsonError>(line).ok())
    else {
        return Error::Other(stderr.trim().to_string()).into();
    };
    let code = error.code.clone();
    Failure {
        error: error_from(error),
        code: Some(code),
    }
}

fn error_from(error: JsonError) -> Error {
    match error.code.as_str() {
        "agent_incompatible" => Error::AgentIncompatible,
        "not_logged_in" => Error::NotSignedIn,
        "locked" => Error::Locked,
        "session_invalid" => Error::SessionInvalid,
        "input_required" => Error::PasswordRequired,
        "incorrect_password" => Error::WrongPassword,
        "two_step_required" => Error::TwoStepRequired {
            methods: error
                .methods
                .iter()
                .filter_map(|id| match id {
                    0 => Some(TwoStepMethod::Authenticator),
                    1 => Some(TwoStepMethod::Email),
                    3 => Some(TwoStepMethod::YubiKey),
                    _ => None,
                })
                .collect(),
        },
        "new_device_code_required" => Error::NewDeviceCodeRequired,
        "registration_required" => Error::RegistrationRequired,
        "incorrect_code" => Error::WrongCode,
        "two_step_unsupported" => Error::TwoStepUnsupported,
        "reprompt_required" => Error::RepromptRequired,
        "touch_id_canceled" => Error::TouchIdCanceled,
        "touch_id_unavailable" => Error::TouchIdUnavailable,
        "not_found" => Error::NotFound,
        "conflict" => Error::Conflict,
        "forbidden" => Error::ReadOnly,
        "invalid_input" => Error::InvalidItem(error.message),
        "network" => Error::Offline,
        "wrong_server" => Error::WrongServer,
        "server" => Error::Server(error.message),
        _ => Error::Other(error.message),
    }
}

pub fn method_id(method: TwoStepMethod) -> u8 {
    match method {
        TwoStepMethod::Authenticator => 0,
        TwoStepMethod::Email => 1,
        TwoStepMethod::YubiKey => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_from(stderr: &str) -> Error {
        failure(stderr).error
    }

    #[test]
    fn errors_come_from_their_code() {
        assert_eq!(
            error_from(r#"{"code":"locked","message":"rbw item list: the vault is locked"}"#),
            Error::Locked
        );
        assert_eq!(
            error_from(
                "warning first\n{\"code\":\"two_step_required\",\"methods\":[0,1,2],\"message\":\"x\"}\n"
            ),
            Error::TwoStepRequired {
                methods: vec![TwoStepMethod::Authenticator, TwoStepMethod::Email]
            }
        );
        assert_eq!(
            error_from(r#"{"code":"server","status":500,"message":"rbw sync: 500"}"#),
            Error::Server("rbw sync: 500".into())
        );
        assert_eq!(
            error_from(r#"{"code":"registration_required","message":"m"}"#),
            Error::RegistrationRequired
        );
        assert_eq!(
            error_from(r#"{"code":"reprompt_required","message":"m"}"#),
            Error::RepromptRequired
        );
        assert_eq!(
            error_from(r#"{"code":"wrong_server","message":"m"}"#),
            Error::WrongServer
        );
        assert_eq!(
            error_from(r#"{"code":"something_new","message":"m"}"#),
            Error::Other("m".into())
        );
        assert_eq!(
            error_from("error: unexpected argument\n"),
            Error::Other("error: unexpected argument".into())
        );
    }

    #[test]
    fn versions_count_for_rbw_ng_only() {
        let enough = |output: &str| Version::of(output).is_enough();
        assert!(enough("rbw-ng 1.19.0\n"));
        assert!(enough("rbw-ng 1.20.3"));
        assert!(enough("rbw-ng 2.0.0-dev"));
        assert!(!enough("rbw-ng 1.18.1\n"));
        assert!(!enough("rbw 1.19.0"));
        assert!(!enough("rbw 1.13.2"));
        assert!(!enough("rbw-ng 1.19"));
        assert!(!enough(""));
        assert_eq!(Version::of("rbw-ng 1.18.1\n").text, "1.18.1");
        assert_eq!(Version::of("rbw 1.13.2\n").text, "rbw 1.13.2");
    }

    #[test]
    fn the_same_release_shares_its_agent() {
        let same = |a: &str, b: &str| Version::of(a).same_release(&Version::of(b));
        assert!(same("rbw-ng 1.19.0", "rbw-ng 1.19.0\n"));
        assert!(same("rbw-ng 1.19.0-dev", "rbw-ng 1.19.0"));
        assert!(!same("rbw-ng 1.18.1", "rbw-ng 1.19.0"));
        assert!(!same("rbw 1.13.2", "rbw 1.13.2"));
        assert_eq!(Version::of("rbw-ng 1.18.1").rbw_ng(), Some("1.18.1"));
        assert_eq!(Version::of("rbw 1.13.2").rbw_ng(), None);
    }

    #[test]
    fn a_bundled_rbw_is_in_an_app() {
        let app = if cfg!(target_os = "macos") {
            "/Applications/Fastwarden.app/Contents/Helpers/rbw"
        } else {
            "/usr/libexec/rbw-desktop/rbw"
        };
        assert!(in_an_app(Path::new(app)));
        assert!(!in_an_app(Path::new("/opt/homebrew/bin/rbw")));
        assert!(!in_an_app(Path::new("/usr/bin/rbw")));
    }

    #[test]
    fn an_app_on_a_disk_image_or_translocated_is_transient() {
        let app = "Fastwarden.app/Contents/Helpers/rbw";
        assert!(transient(&PathBuf::from("/Volumes/Fastwarden").join(app)));
        assert!(transient(
            &PathBuf::from("/private/var/folders/x/T/AppTranslocation/1A2B/d").join(app)
        ));
        assert!(!transient(&PathBuf::from("/Applications").join(app)));
        assert!(!transient(&PathBuf::from("/opt/homebrew/bin/rbw")));
    }

    #[cfg(unix)] // runs Unix programs
    #[test]
    fn runs_with_a_timeout_and_reports_a_missing_rbw() {
        let rbw = Rbw::at(PathBuf::from("/nonexistent/rbw"));
        assert_eq!(
            rbw.run(None, &["status"], None, Wait::Local)
                .unwrap_err()
                .error,
            Error::RbwNotFound
        );
        assert_eq!(
            failure(r#"{"code":"two_step_code_sent","message":"m"}"#)
                .code
                .as_deref(),
            Some("two_step_code_sent")
        );
        let sleep = Rbw::at(PathBuf::from("/bin/sleep"));
        let start = Instant::now();
        let output = sleep.run(None, &["0.05"], None, Wait::Local).unwrap();
        assert!(output.is_empty());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn reads_more_than_its_first_buffer() {
        let input: Vec<u8> = (0..OUTPUT_CAPACITY * 3 + 17).map(|i| i as u8).collect();
        let output = read_all(Some(std::io::Cursor::new(input.clone())));
        assert_eq!(*output, input);
        assert!(read_all(None::<std::io::Empty>).is_empty());
    }

    #[cfg(unix)] // runs Unix programs
    #[test]
    fn asks_the_version_once() {
        let rbw = Rbw::at(PathBuf::from("/bin/echo"));
        let first: *const Version = rbw.version().unwrap();
        let second: *const Version = rbw.version().unwrap();
        assert_eq!(first, second);
        assert_eq!(rbw.version().unwrap().rbw_ng(), None);
    }

    #[cfg(unix)] // runs Unix programs
    #[test]
    fn a_program_left_with_its_pipes_doesnt_hold_up_a_timeout() {
        // the shell ends at the deadline, its child keeps stdout and stderr
        let shell = Rbw::at(PathBuf::from("/bin/sh"));
        let start = Instant::now();
        let failure = shell
            .run_within(
                None,
                &["-c", "sleep 3 & sleep 3"],
                None,
                &[],
                Duration::from_millis(200),
            )
            .unwrap_err();
        assert_eq!(failure.error, Error::Timeout);
        assert!(start.elapsed() < Duration::from_secs(2));

        // the shell ends at once, its child keeps them past the deadline
        let start = Instant::now();
        let failure = shell
            .run_within(
                None,
                &["-c", "sleep 3 &"],
                None,
                &[],
                Duration::from_millis(200),
            )
            .unwrap_err();
        assert_eq!(failure.error, Error::Timeout);
        assert!(start.elapsed() < Duration::from_secs(2));

        // and one that closes them answers as usual
        let output = shell
            .run_within(
                None,
                &["-c", "echo hi; sleep 3 >/dev/null 2>&1 &"],
                None,
                &[],
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(&output[..], b"hi\n");
    }

    #[cfg(unix)] // runs Unix programs
    #[test]
    fn times_out_while_rbw_doesnt_read_its_input() {
        // more than a pipe holds, to a program that never reads it
        let input = vec![b'x'; 1024 * 1024];
        let sleep = Rbw::at(PathBuf::from("/bin/sleep"));
        let start = Instant::now();
        let failure = sleep
            .run_within(None, &["10"], Some(&input), &[], Duration::from_millis(200))
            .unwrap_err();
        assert_eq!(failure.error, Error::Timeout);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
