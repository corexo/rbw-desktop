"""Package the shared Chrome Web Store / Microsoft Edge Add-ons upload."""

import json
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

BROWSER = Path(__file__).resolve().parent
OUTPUT = BROWSER.parent / 'target' / 'packages' / 'Fastwarden-Chromium.zip'


def files():
    # Only the login UI is shared with Gecko. Adapt its Promise-based API in
    # a local scope, without changing Firefox or exposing globals to the page.
    for name in ('manifest.json', 'worker.js'):
        yield name, (BROWSER / 'chromium' / name).read_bytes()
    for name in ('icon.png', 'popup.html', 'popup.js', 'content.js'):
        data = (BROWSER / 'zen' / name).read_bytes()
        if name.endswith('.js'):
            data = b'((browser) => {\n' + data + b'\n})(chrome);\n'
        yield name, data


def package(output):
    payload = dict(files())
    manifest = json.loads(payload['manifest.json'])
    if manifest['manifest_version'] != 3 or 'key' in manifest or 'update_url' in manifest:
        raise ValueError('Expected an MV3 manifest with store-managed identity and updates')
    with ZipFile(output, 'w') as archive:
        for name, data in sorted(payload.items()):
            entry = ZipInfo(name)  # fixed timestamps, permissions and platform
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, data, compress_type=ZIP_DEFLATED)


if __name__ == '__main__':
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    package(OUTPUT)
    print(OUTPUT)
