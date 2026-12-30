"""Check both store uploads in memory, without a profile or the desktop app."""

import io
import json
from pathlib import Path
import sys
import unittest
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from package import package


class ChromiumPackage(unittest.TestCase):
    def test_reproducible_login_only_upload(self):
        first, second = io.BytesIO(), io.BytesIO()
        package(first)
        package(second)
        self.assertEqual(first.getvalue(), second.getvalue())
        with ZipFile(first) as upload:
            self.assertIsNone(upload.testzip())
            self.assertCountEqual(upload.namelist(), [
                'manifest.json', 'worker.js', 'content.js', 'popup.js', 'popup.html', 'icon.png',
            ])
            manifest = json.loads(upload.read('manifest.json'))
            self.assertEqual(manifest['manifest_version'], 3)
            self.assertEqual(manifest['permissions'], ['nativeMessaging'])
            self.assertEqual(manifest['host_permissions'], ['http://*/*', 'https://*/*'])
            self.assertEqual(manifest['background'], {'service_worker': 'worker.js'})
            self.assertEqual(manifest['action']['default_popup'], 'popup.html')
            self.assertNotIn('browser_specific_settings', manifest)
            self.assertNotIn('key', manifest)
            self.assertNotIn('update_url', manifest)
            script, = manifest['content_scripts']
            self.assertEqual(script['matches'], manifest['host_permissions'])
            self.assertEqual(script['js'], ['content.js'])
            self.assertFalse(script.get('all_frames'))
            for name in ('popup.js', 'content.js'):
                self.assertTrue(upload.read(name).endswith(b'})(chrome);\n'))


if __name__ == '__main__':
    unittest.main()
