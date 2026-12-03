"""Offline tests of the archive contract and provenance policy wiring."""
import io
import json
import subprocess
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import release


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.ver = '0.2.0-alpha.6'
        self.commit = '1' * 40
        self.dist = self.root / 'dist'
        self.dist.mkdir()
        self.verify = self.root / 'verify'
        self.verify.mkdir()
        self.out = self.root / 'out'
        self.out.mkdir()
        self.linux, self.windows = release.TARGETS

    def archive(self, target, extra=None):
        path = self.dist / release.filename(self.ver, target)
        bins, ext = release.TARGETS[target]
        names = list(bins + release.DOCS)
        if extra is not None:
            names[0] = extra
        if ext == '.zip':
            with zipfile.ZipFile(path, 'w') as z:
                for name in names:
                    z.writestr(name, name.encode())
        else:
            with tarfile.open(path, 'w:gz') as tar:
                for name in names:
                    info = tarfile.TarInfo(name)
                    data = name.encode()
                    info.size = len(data)
                    tar.addfile(info, io.BytesIO(data))
        return path

    def make_manifest(self):
        with patch.object(release, 'DIST', self.dist):
            release.inventory(self.ver, self.commit)
        (self.dist / 'release.json.sigstore.json').write_bytes(b'mock bundle')
        return self.dist / 'release.json'

    def test_archive_allowlist_on_both_platforms(self):
        for target in release.TARGETS:
            with self.subTest(target=target), tempfile.TemporaryDirectory() as unpacked:
                out = Path(unpacked)
                release.unpack(self.archive(target), out, target)
                self.assertEqual({p.name for p in out.iterdir()}, set(release.TARGETS[target][0] + release.DOCS))
            with self.assertRaises(ValueError):
                release.unpack(self.archive(target, '../escape'), self.out, target)
            self.assertFalse((self.root / 'escape').exists())

    def test_inventory_rejects_partial_matrix(self):
        self.archive(self.linux)
        with self.assertRaisesRegex(ValueError, 'target matrix'):
            self.make_manifest()
        self.archive(self.windows)
        manifest = json.loads(self.make_manifest().read_bytes())
        self.assertEqual(manifest['product'], 'vr')
        self.assertEqual(manifest['commit'], self.commit)
        self.assertEqual(set(manifest['assets']), set(release.TARGETS))

    @patch('release.gh_cli', return_value=Path('/trusted/bin/gh'))
    @patch('release.subprocess.run')
    def test_policy_binds_workflow_ref_and_commit_and_rejects_tampered_asset(self, run, _):
        self.archive(self.linux)
        zip_path = self.archive(self.windows)
        self.make_manifest()
        for rehearsal, ref in [(False, f'refs/tags/v{self.ver}'), (True, release.MAIN)]:
            release.verify(self.dist, self.ver, self.commit, rehearsal)
            cmd = run.call_args.args[0]
            self.assertIn(f'https://github.com/{release.REPO}/{release.WORKFLOW}@{ref}', cmd)
            self.assertEqual(cmd[cmd.index('--source-ref') + 1], ref)
            self.assertEqual(cmd[cmd.index('--source-digest') + 1], self.commit)
            self.assertTrue(run.call_args.kwargs['check'])
        zip_path.write_bytes(b'x' * zip_path.stat().st_size)
        with self.assertRaisesRegex(ValueError, 'SHA-256'):
            release.verify(self.dist, self.ver, self.commit, True)

    @patch('release.gh_cli', return_value=Path('/trusted/bin/gh'))
    @patch('release.subprocess.run', side_effect=subprocess.CalledProcessError(1, 'gh'))
    def test_signature_failure_precedes_manifest_parsing(self, _, __):
        self.archive(self.linux)
        self.archive(self.windows)
        self.make_manifest().write_bytes(b'not JSON')
        with self.assertRaises(subprocess.CalledProcessError):
            release.verify(self.dist, self.ver, self.commit, True)


if __name__ == '__main__':
    unittest.main()
