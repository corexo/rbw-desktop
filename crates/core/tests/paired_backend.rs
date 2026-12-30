//! Local compatibility check; no account or server required. Run the test
//! binary with RBW_DESKTOP_RBW pointing at the companion build and an empty
//! temporary HOME and XDG directories.
use rbw_desktop_core::{Backend, RBW_ENV, RbwBackend};

#[test]
#[ignore = "requires the companion rbw build and an isolated home"]
fn paired_backend() {
    let binary = std::env::var_os(RBW_ENV).expect("set the companion binary path");
    assert!(std::path::Path::new(&binary).is_absolute());
    let backend = RbwBackend::new().expect("desktop should recognize the companion rbw");
    assert!(backend.supports_account_copy());
    assert!(backend.attachments().is_some());
    assert!(backend.organization_admin().is_some());
    assert!(backend.sends().is_some());
    assert!(backend.accounts().expect("profile discovery").is_empty());
    for command in ["attachment", "organization", "send", "transfer"] {
        let output = std::process::Command::new(&binary)
            .args([command, "--help"])
            .output()
            .expect("start companion CLI");
        assert!(output.status.success(), "CLI did not recognize {command}");
    }
}
