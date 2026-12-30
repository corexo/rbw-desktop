# Organization administration

Open **Settings → Accounts** (Preferences on GNOME), unlock the account and
choose **Organizations → Show**. This needs the matching rbw-ng build with
`rbw organization`; the version number alone does not guarantee support.
The demo backend does not expose this entry.

The list shows the account's memberships, roles and states. For an enabled
organization where the account is a confirmed owner or administrator:

- **Members** lists members and their roles and states.
- **Collections** lists names opened by the unlocked rbw agent. If the
  organization is new, sync and unlock again before retrying.
- **Revoke…** blocks a confirmed regular member's access without removing
  them. **Restore…** re-enables access for a revoked regular member. Check
  the email and organization and choose the explicit confirmation or Cancel.
  Neither action changes a role, deletes data or edits collection assignments.

These are online requests, not a local editable cache. Returning to the
organization list fetches it again. A successful change reloads members. If a
request times out, check the member list before retrying: the server may have
applied it. Lock or sign-out drops the view and pending confirmation but cannot
recall a request already sent. Server permissions remain authoritative.

No invitations, removals, role edits, collection writes, custom-role
delegation or paginated directory results are supported here.
