//! Formatting and removal matching for a login's passkeys.

use rbw_desktop_core::Passkey;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// The main line for a passkey row: username, display name, website id, or a fallback.
pub(super) fn title(passkey: &Passkey) -> String {
    non_empty(passkey.user_name.as_deref())
        .or_else(|| non_empty(passkey.user_display_name.as_deref()))
        .or_else(|| non_empty(Some(passkey.rp_id.as_str())))
        .unwrap_or("Passkey")
        .to_string()
}

/// The secondary line for a passkey row: the website id (when not repeated from
/// [`title`]) and the creation date.
pub(super) fn subtitle(passkey: &Passkey) -> Option<String> {
    let shown_title = title(passkey);
    let mut parts = Vec::new();
    if let Some(rp_id) = non_empty(Some(passkey.rp_id.as_str()))
        && rp_id != shown_title
    {
        parts.push(rp_id.to_string());
    }
    if let Some(date) = format_date(&passkey.creation_date) {
        parts.push(format!("Created {date}"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// How the confirmation alert names the passkey being removed.
pub(super) fn dialog_label(passkey: &Passkey) -> Option<String> {
    non_empty(Some(passkey.rp_id.as_str()))
        .or_else(|| non_empty(passkey.user_name.as_deref()))
        .or_else(|| non_empty(passkey.user_display_name.as_deref()))
        .map(str::to_string)
}

/// Identifies one passkey row across a confirmation dialog and background edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub index: usize,
    pub credential_id: String,
    pub rp_id: String,
}

impl Target {
    pub(super) fn of(index: usize, passkey: &Passkey) -> Self {
        Self {
            index,
            credential_id: passkey.credential_id.clone(),
            rp_id: passkey.rp_id.clone(),
        }
    }

    fn matches(&self, passkey: &Passkey) -> bool {
        passkey.credential_id == self.credential_id && passkey.rp_id == self.rp_id
    }
}

/// Removes the passkey identified by `target` from `passkeys`.
///
/// Checks `target.index` first, then falls back to matching `(credential_id, rp_id)`
/// when non-empty in case another passkey shifted indices meanwhile.
pub(super) fn remove_from(passkeys: &mut Vec<Passkey>, target: &Target) -> bool {
    if passkeys
        .get(target.index)
        .is_some_and(|passkey| target.matches(passkey))
    {
        passkeys.remove(target.index);
        return true;
    }
    if !target.credential_id.is_empty()
        && let Some(pos) = passkeys.iter().position(|passkey| target.matches(passkey))
    {
        passkeys.remove(pos);
        return true;
    }
    false
}

/// Formats a `YYYY-MM-DD` date prefix (optionally followed by `'T'`, `'t'`, or `' '`)
/// as `Mon D, YYYY`.
fn format_date(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let bytes = raw.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if bytes.len() > 10 && !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let year = std::str::from_utf8(&bytes[0..4]).ok()?;
    if !year.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let month: usize = parse_two_digits(&bytes[5..7])?;
    let day: u8 = parse_two_digits(&bytes[8..10])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(format!("{} {}, {year}", MONTHS[month - 1], day))
}

fn parse_two_digits<T: From<u8>>(bytes: &[u8]) -> Option<T> {
    if bytes.len() != 2 || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(T::from((bytes[0] - b'0') * 10 + (bytes[1] - b'0')))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passkey(
        credential_id: &str,
        rp_id: &str,
        user_name: Option<&str>,
        user_display_name: Option<&str>,
        creation_date: &str,
    ) -> Passkey {
        Passkey {
            credential_id: credential_id.into(),
            rp_id: rp_id.into(),
            user_name: user_name.map(str::to_string),
            user_display_name: user_display_name.map(str::to_string),
            creation_date: creation_date.into(),
            ..Passkey::default()
        }
    }

    #[test]
    fn titles_pick_first_non_empty_name_or_fallback() {
        assert_eq!(
            title(&passkey(
                "1",
                "github.com",
                Some("  alex  "),
                Some("Alex"),
                ""
            )),
            "alex"
        );
        assert_eq!(
            title(&passkey(
                "1",
                "github.com",
                Some("  "),
                Some(" Alex Martin "),
                ""
            )),
            "Alex Martin"
        );
        assert_eq!(
            title(&passkey("1", " github.com ", None, Some(""), "")),
            "github.com"
        );
        assert_eq!(title(&passkey("1", " ", None, None, "")), "Passkey");
    }

    #[test]
    fn subtitles_include_distinct_rp_id_and_formatted_valid_dates() {
        assert_eq!(
            subtitle(&passkey(
                "1",
                "github.com",
                Some("alex"),
                None,
                "2026-12-11T15:39:28Z"
            ))
            .as_deref(),
            Some("github.com · Created Dec 11, 2026")
        );
        assert_eq!(
            subtitle(&passkey(
                "1",
                "github.com",
                Some("alex"),
                None,
                "2026-03-04"
            ))
            .as_deref(),
            Some("github.com · Created Mar 4, 2026")
        );
        // When title already fell back to rp_id, rp_id is not repeated in subtitle.
        assert_eq!(
            subtitle(&passkey(
                "1",
                "github.com",
                None,
                None,
                "2026-01-09 12:00:00Z"
            ))
            .as_deref(),
            Some("Created Jan 9, 2026")
        );
        // Invalid dates are omitted; empty rp_id + invalid date yields None.
        for bad in [
            "",
            "2026-13-01",
            "2026-00-10",
            "2026-02-00",
            "2026-02-32",
            "2026-02-10extra",
            "not-a-date",
        ] {
            assert_eq!(
                subtitle(&passkey("1", "", Some("alex"), None, bad)),
                None,
                "{bad}"
            );
            assert_eq!(
                subtitle(&passkey("1", "github.com", Some("alex"), None, bad)).as_deref(),
                Some("github.com"),
                "{bad}"
            );
        }
    }

    #[test]
    fn dialog_labels_prefer_rp_id_then_user_names() {
        assert_eq!(
            dialog_label(&passkey("1", "github.com", Some("alex"), Some("Alex"), "")).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            dialog_label(&passkey("1", " ", Some(" alex "), Some("Alex"), "")).as_deref(),
            Some("alex")
        );
        assert_eq!(
            dialog_label(&passkey("1", "", None, Some(" Alex "), "")).as_deref(),
            Some("Alex")
        );
        assert_eq!(
            dialog_label(&passkey("1", "", Some(""), Some(" "), "")),
            None
        );
    }

    #[test]
    fn removing_matches_exact_index_shifted_index_and_last_item() {
        let first = passkey("cred-1", "github.com", Some("a"), None, "");
        let second = passkey("cred-2", "github.com", Some("b"), None, "");
        let target_second = Target::of(1, &second);

        // Exact index match (even with empty credential_id).
        let empty_cred = passkey("", "github.com", Some("x"), None, "");
        let mut only_empty = vec![empty_cred.clone()];
        assert!(remove_from(&mut only_empty, &Target::of(0, &empty_cred)));
        assert!(only_empty.is_empty());

        // Shifted index falls back to (credential_id, rp_id).
        let mut shifted = vec![second.clone(), first.clone()];
        assert!(remove_from(&mut shifted, &target_second));
        assert_eq!(shifted, vec![first.clone()]);

        // Missing or mismatched rp_id is not removed.
        assert!(!remove_from(
            &mut shifted,
            &Target {
                index: 0,
                credential_id: "cred-1".into(),
                rp_id: "other.example".into(),
            }
        ));
        assert!(!remove_from(
            &mut shifted,
            &Target {
                index: 5,
                credential_id: String::new(),
                rp_id: "github.com".into(),
            }
        ));
        assert_eq!(shifted.len(), 1);

        // Removing the last passkey empties the vector.
        assert!(remove_from(&mut shifted, &Target::of(0, &first)));
        assert!(shifted.is_empty());
    }
}
