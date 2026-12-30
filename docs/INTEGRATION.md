# Paired desktop and rbw-ng preview

These are source changes, not a release. The desktop, CLI and agent must be validated together. The revision in `packaging/rbw-ng-revision` predates the new operations. Do not distribute this combination or rely on the app's version check to detect a mismatched agent. For local validation use the matching rbw-ng integration checkout, not a system binary. Before packaging, review and publish the backend revision, then update the pin to that exact commit and verify the bundled agent and CLI.

## Available operations and limits

- **Copy between accounts:** select an unlocked destination and check the source and destination before confirming. Only supported private logins and secure notes can be copied. Unsupported fields are rejected rather than discarded. A partial failure may leave copies on the destination; inspect it before retrying. No source deletion: the server cannot guarantee revision-conditional removal.
- **[Attachments](ATTACHMENTS.md):** online only, up to 16 MiB. No external blob storage or two-stage upload.
- **Send:** use the sidebar to create a text (up to 1,000 bytes) or file (up to 32 MiB, direct v2 upload) Send. Set access limits and expiry, copy its link, disable, enable or delete it. Treat the link as sensitive. No Azure upload or in-place editing of contents.
- **[Organizations](organizations.md):** view members and collections, revoke or restore eligible members' access. Not a replacement for the web admin console: invitations, roles and collection edits are not included.
- **Windows:** Auto-Type only targets confirmed native password controls. No global typing. Focus checks and delivery are not atomic. See [signing](../packaging/windows/signing.md) for the optional release step.
- **Chromium:** see [browser setup](DEVELOPMENT.md#chrome-and-edge-mv3-preview). Login support requires configured extension IDs. Passkeys remain with the browser.

Before release, verify with disposable accounts and synthetic records, including lock, sign-out, permission changes, cancellation and interrupted transfers. Platform-specific behavior needs checks on the target operating systems. Store submission, signing and deployment are separate actions.
