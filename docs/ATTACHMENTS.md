# Item attachments

Use **Show Attachments** at the bottom of an unlocked item's detail. The
list is fetched from the server on request, never while searching or
prefetching. It shows the encrypted size, which includes storage overhead.
Use **Refresh Attachments** to see changes made elsewhere.

* **Save As…** writes a decrypted copy. Choose a **new** file and give it
  the name you want. The suggested name is always `attachment.bin`; no
  server-supplied path or extension goes into the file dialog. Locking the
  vault does not remove a copy you saved.
* **Add File…** sends one regular file. Its name and contents are encrypted
  by rbw-agent. The original stays on disk.
* **Delete…** permanently removes only the chosen attachment, not the
  item. The confirmation defaults to Cancel. A read-only item has neither
  Add nor Delete.

This needs an `rbw` **and** `rbw-agent` with `attachment` support, not just
an older installation with the same version number. Demo vaults have no
attachment controls. Desktop uses the system file picker (on Linux, the
file chooser portal). The account must be online and allowed to store
attachments. The supported transfer size is 16 MiB per file. Downloads
require a wrapped file key and a same-origin signed attachment URL without
redirects; uploads require the single-request Vaultwarden multipart API.
There is no external blob-store upload or download. A transfer already
sent to the server can finish after you leave an item; refresh the list
before retrying a change after a timeout.
