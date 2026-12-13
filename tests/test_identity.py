"""Offline regressions for the release artifact checks."""
import gzip
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import check_identity as identity


class ArtifactTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_web_requires_entry_and_checks_binary_assets(self):
        assets = self.root / 'assets'
        assets.mkdir()
        (assets / 'page.html').write_text('Phone Use')
        (assets / 'app.js').write_text('phone_status')
        wasm = assets / 'app.wasm'
        wasm.write_bytes(b'\x00asm\x00iphone_status')
        self.assertIn('incomplete web build', next(identity.check_web(self.root)))
        (self.root / 'index.html').write_text('Phone Use')
        self.assertEqual(list(identity.check_web(self.root)), [])
        wasm.write_bytes(b'\x00asm\x00iPhone-Control')
        self.assertIn('legacy brand', next(identity.check_web(self.root)))

    def test_debian_plain_and_compressed(self):
        for name, source in [('copyright', 'LICENSE'), ('THIRD_PARTY.md', 'THIRD_PARTY.md')]:
            (self.root / name).write_bytes((identity.ROOT / source).read_bytes())
        self.assertEqual(list(identity.check_debian(self.root)), [])
        for path in list(self.root.iterdir()):
            (self.root / (path.name + '.gz')).write_bytes(gzip.compress(path.read_bytes()))
            path.unlink()
            self.assertEqual(list(identity.check_debian(self.root)), [])

    def test_debian_requires_inherited_notice_grant_and_attribution(self):
        license_text = (identity.ROOT / 'LICENSE').read_text()
        for phrase in ('2026 iphone-control contributors', 'Permission is hereby granted'):
            (self.root / 'copyright').write_text(license_text.replace(phrase, ''))
            (self.root / 'THIRD_PARTY.md').write_text('Phone Use')
            errors = list(identity.check_debian(self.root))
            self.assertEqual(len(errors), 2)
            self.assertIn(phrase, errors[0])
            self.assertIn('third-party notice', errors[1])

    def test_debian_reports_both_missing_and_corrupt_documents(self):
        (self.root / 'copyright.gz').write_bytes(b'invalid gzip')
        errors = list(identity.check_debian(self.root))
        self.assertEqual(len(errors), 2)
        self.assertIn('cannot read copyright', errors[0])
        self.assertIn('cannot read THIRD_PARTY.md', errors[1])
