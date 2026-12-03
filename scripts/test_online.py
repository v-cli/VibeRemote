"""Exercise official-source routing and the signed-metadata-before-archive transaction."""
import argparse
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch
from urllib.request import Request
import zipfile

import managed
import online
import release


class FixtureRemote:
    def __init__(self, directory, version, target, commit):
        self.directory, self.version, self.target, self.commit = directory, version, target, commit
        self.asset = release.filename(version, target, managed=True)
        self.calls = []
        self.listing = [dict(tag_name='v' + version, draft=False, prerelease=False)]
        self.tag_object = 'b' * 40

    def api(self, suffix):
        self.calls.append(suffix)
        if suffix.startswith('/releases?'):
            return self.listing
        if suffix == '/releases/tags/v' + self.version:
            return dict(**self.listing[0], assets=[dict(name=name, state='uploaded',
                        browser_download_url='https://invalid.example/not-trusted')
                        for name in (online.MANIFEST, online.BUNDLE, self.asset)])
        if suffix == '/git/ref/tags/v' + self.version:
            return dict(ref='refs/tags/v' + self.version, object=dict(type='tag', sha=self.tag_object))
        if suffix == '/git/tags/' + self.tag_object:
            return dict(sha=self.tag_object, object=dict(type='commit', sha=self.commit))
        raise AssertionError(suffix)

    def receive(self, url, limit, destination, exact=False):
        name = url.rsplit('/', 1)[1]
        assert url == online.WEB + '/v' + self.version + '/' + name
        self.calls.append(name)
        data = (self.directory / name).read_bytes()
        assert len(data) <= limit and (not exact or len(data) == limit)
        destination.write_bytes(data)


class OnlineTests(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        root = Path(t.name).resolve()
        self.install, self.dist = root / 'install', root / 'dist'
        self.dist.mkdir()
        self.target = release.host_target()
        self.current, self.new, self.commit = '1.0.0', '1.0.1', 'a' * 40
        self.install.mkdir(mode=0o700)
        (self.install / 'bin').mkdir()
        (self.install / 'versions').mkdir()
        generation = self.install / 'versions' / self.current
        generation.mkdir()
        for name in managed.files(self.target):
            (generation / name).write_bytes(name.encode())
        (generation / 'hashes.json').write_text(json.dumps(managed.hashes(generation, managed.files(self.target))))
        for name in release.TARGETS[self.target][0]:
            (self.install / 'bin' / name).write_bytes(name.encode())
        (self.install / 'update.lock').write_bytes(b'0')
        (self.install / 'receipt.json').write_text(json.dumps(managed.record(self.install, self.target, False)))
        managed.switch(self.install, [self.current])
        self.running = generation / release.TARGETS[self.target][0][0]
        self.remote = FixtureRemote(self.dist, self.new, self.target, self.commit)
        for target in release.TARGETS:
            name = release.filename(self.new, target, managed=True)
            inputs = managed.files(target)
            if name.endswith('.zip'):
                with zipfile.ZipFile(self.dist / name, 'w') as archive:
                    for file in inputs:
                        archive.writestr(file, file.encode())
            else:
                with tarfile.open(self.dist / name, 'w:gz') as archive:
                    for file in inputs:
                        meta = tarfile.TarInfo(file)
                        meta.size = len(file.encode())
                        archive.addfile(meta, io.BytesIO(file.encode()))
        with patch.object(release, 'DIST', self.dist):
            release.inventory(self.new, self.commit, managed=True)
        (self.dist / online.BUNDLE).write_bytes(b'fixture attestation')

    def apply(self):
        a = argparse.Namespace(action='online', root=self.install, running=self.running, rehearsal=False)
        with patch('managed.online.Remote', return_value=self.remote), patch('managed.smoke'):
            return managed.apply(a), a.status

    @patch('release.gh_cli', return_value=Path('/trusted/bin/gh'))
    def test_transaction_downloads_only_after_formal_attestation(self, _):
        def verify_command(cmd, **kwargs):
            self.assertIn(f'https://github.com/{release.REPO}/{release.FORMAL_WORKFLOW}@refs/tags/v{self.new}', cmd)
            self.assertIn(self.commit, cmd)
            self.assertNotIn(self.remote.asset, self.remote.calls)
            self.remote.calls.append('verified')
        with patch('release.subprocess.run', side_effect=verify_command):
            self.assertEqual(self.apply(), (self.new, 'upgraded'))
        self.assertEqual(self.remote.calls[-4:], [online.MANIFEST, online.BUNDLE, 'verified', self.remote.asset])
        self.assertEqual(managed.active(self.install), [self.new, self.current])

    @patch('release.gh_cli', return_value=Path('/trusted/bin/gh'))
    def test_failure_does_not_activate_or_fetch_unsigned_payload(self, _):
        with patch('release.subprocess.run', side_effect=subprocess.CalledProcessError(1, 'gh')):
            with self.assertRaises(subprocess.CalledProcessError):
                self.apply()
        self.assertNotIn(self.remote.asset, self.remote.calls)
        path = self.dist / self.remote.asset
        path.write_bytes(b'X' * path.stat().st_size)
        with patch('release.subprocess.run'), self.assertRaisesRegex(ValueError, 'SHA-256'):
            self.apply()
        self.assertEqual(managed.active(self.install), [self.current])

    def test_rehearsal_receipt_is_refused_before_any_network(self):
        (self.install / 'receipt.json').write_text(json.dumps(managed.record(self.install, self.target, True)))
        with self.assertRaisesRegex(ValueError, 'not this managed'):
            self.apply()
        self.assertFalse(self.remote.calls)

    def test_stable_ignores_prereleases_and_older_release_never_downgrades(self):
        for tags, status in [(['v1.0.1-alpha.1'], 'noEligibleRelease'), (['v0.9.0'], 'upToDate'),
                             (['v1.0.0+other'], 'upToDate'), ([], 'noEligibleRelease')]:
            self.remote.listing = [dict(tag_name=tag, draft=False, prerelease=False) for tag in tags]
            self.assertEqual(self.apply(), (self.current, status))
        self.assertEqual(managed.active(self.install), [self.current])
        self.assertTrue(all(call.startswith('/releases?') for call in self.remote.calls))

    def test_redirects_are_only_from_fixed_product_origin_to_cdn(self):
        redirect = online.Redirect()
        asset = f'{online.WEB}/v1.0.1/release.json'
        cdn = 'https://release-assets.githubusercontent.com/a?signature=test'
        next_req = redirect.redirect_request(Request(asset), None, 302, '', {}, cdn)
        self.assertEqual(next_req.full_url, cdn)
        self.assertIsNone(next_req.get_header('Authorization'))
        for origin, destination in [(online.API, cdn), (cdn, cdn), (asset, 'http://objects.githubusercontent.com/a'),
                                    (asset, 'https://objects.githubusercontent.com.evil.invalid/a'),
                                    (asset, 'https://secret@objects.githubusercontent.com/a')]:
            with self.assertRaises(ValueError):
                redirect.redirect_request(Request(origin), None, 302, '', {}, destination)


if __name__ == '__main__':
    unittest.main()
