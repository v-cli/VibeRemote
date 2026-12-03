"""Offline coverage of the transaction bookkeeping, including failed pointer replacement."""
import argparse
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import managed
import release


class ManagedTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve() / 'installation'
        self.target = release.host_target()
        self.bins = release.TARGETS[self.target][0]
        self.first, self.second = '1.0.0-alpha.9', '1.0.0-alpha.10'
        p = patch('managed.stage', side_effect=self.synthetic_stage)
        p.start()
        self.addCleanup(p.stop)
        p = patch('managed.smoke')
        p.start()
        self.addCleanup(p.stop)

    def synthetic_stage(self, a, tmp, target):
        stage = tmp / 'payload'
        stage.mkdir()
        for name in managed.files(target):
            (stage / name).write_text(name + a.version, encoding='utf-8')
        hashes = managed.hashes(stage, managed.files(target))
        (stage / 'hashes.json').write_text(json.dumps(hashes), encoding='utf-8')
        return stage, hashes

    def apply(self, action, new, old=None):
        running = self.root / 'versions' / old / self.bins[0] if old else None
        return managed.apply(argparse.Namespace(root=self.root, action=action, version=new, running=running, rehearsal=True))

    def test_failed_switch_preserves_both_entry_points(self):
        self.assertEqual(self.apply('install', self.first), self.first)
        before = managed.record(self.root, self.target, True)
        with patch('managed.os.replace', side_effect=PermissionError('pointer busy')):
            with self.assertRaises(PermissionError):
                self.apply('upgrade', self.second, self.first)
        self.assertEqual(managed.active(self.root), [self.first])
        self.assertEqual(managed.record(self.root, self.target, True), before)
        # Retrying may reuse an identical staged generation; launcher bytes never change.
        self.assertEqual(self.apply('upgrade', self.second, self.first), self.second)
        self.assertEqual(self.apply('rollback', None, self.second), self.first)
        self.assertEqual(managed.active(self.root), [self.first])
        self.assertEqual(managed.record(self.root, self.target, True), before)

    def test_new_root_normalizes_only_a_physical_parent(self):
        parent = self.root.parent / 'Long Managed Candidate Directory'
        parent.mkdir()
        child = parent / 'not-created'
        self.assertEqual(managed.physical(child), child)
        self.assertFalse(child.exists())
        if os.name == 'nt':
            import ctypes
            short = ctypes.create_unicode_buffer(1024)
            size = ctypes.windll.kernel32.GetShortPathNameW(str(parent), short, len(short))
            if 0 < size < len(short):
                self.assertEqual(managed.physical(Path(short.value) / child.name), child)
        else:
            link = self.root.parent / 'link'
            link.symlink_to(parent, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, 'links and reparse points'):
                managed.physical(link / child.name)

    def test_lock_and_altered_launchers_do_not_advance(self):
        self.apply('install', self.first)
        with managed.locked(self.root), self.assertRaises(OSError):
            self.apply('upgrade', self.second, self.first)
        (self.root / 'bin' / self.bins[1]).write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'launcher changed'):
            self.apply('upgrade', self.second, self.first)
        self.assertEqual(managed.active(self.root), [self.first])


if __name__ == '__main__':
    unittest.main()
