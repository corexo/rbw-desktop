#[cfg(windows)]
fn main() {
    use rbw_desktop_core::{AccountId, Backend, LockState, RbwBackend};

    let profile = std::env::args().nth(1).expect("isolated profile");
    let suffix = profile.strip_prefix("fwsmoke-").expect("smoke profile");
    assert!(suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let id = AccountId::new(profile);
    let backend = RbwBackend::new().expect("adjacent rbw.exe");
    assert_eq!(backend.account(&id).unwrap().state, LockState::SignedOut);
    backend
        .lock(&id)
        .expect("real agent must acknowledge Lock over IPC");
    println!("RbwBackend: Lock ACK from sibling rbw-ng agent");
}

#[cfg(not(windows))]
fn main() {}
