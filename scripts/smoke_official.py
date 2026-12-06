"""Acceptance against public official pre-releases, using an isolated installation."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import managed
import online
import release


def smoke(base, next_version, base_commit, next_commit):
    target = release.host_target()
    bins = release.TARGETS[target][0]
    remote = online.Remote()
    for version, commit in [(base, base_commit), (next_version, next_commit)]:
        if version is None:
            continue
        release.validate_expected(version, commit)
        row = remote.api('/releases/tags/v' + version)
        assert row['tag_name'] == 'v' + version and row['draft'] is False
        # The installed base may have the GitHub Latest badge (alpha.7).
        # A new preview candidate must still be published as a Pre-release.
        if version == next_version:
            assert row['prerelease'] is True
        assert online.commit_for(remote, 'v' + version) == commit
    with tempfile.TemporaryDirectory(prefix='vr official acceptance ') as tmp:
        temp = Path(tmp).resolve()
        bundle, stage, boot, work = [temp / p for p in ('bundle', 'verify', 'bootstrap', 'work')]
        for path in (bundle, stage, boot, work):
            path.mkdir()
        source, commit = online.prepare(remote, base, target, managed.precedence, base)
        assert commit == base_commit
        online.fetch_metadata(remote, source, bundle)
        assets = release.verified_manifest(bundle, base, commit, False, stage, managed=True)
        online.fetch_archive(remote, source, bundle, assets[target])
        verified = release.verified_archive(bundle, stage, assets[target])
        release.unpack(verified, boot, target, managed=True)
        bootstrap = boot / bins[0]
        if os.name != 'nt':
            bootstrap.chmod(0o755)
        root = temp / 'installed'
        env = dict(os.environ, VIBEREMOTE_HOME=str(work / 'state'), VIBE_HOME=str(work / 'legacy'))

        def command(exe, *args, override=None):
            p = subprocess.run([str(exe), *map(str, args)], cwd=work, env=env if override is None else override,
                               capture_output=True, text=True, encoding='utf-8', timeout=240)
            assert p.returncode == 0 and not p.stderr, (p.returncode, p.stdout, p.stderr)
            return p.stdout.strip()

        def update(exe, *args, override=None):
            out = json.loads(command(exe, 'update', '--json', *args, override=override))
            assert out['protocolVersion'] == '2.0' and out['ok'], out
            print(json.dumps(out), flush=True)
            return out['data']

        def versions(expected):
            for name in bins:
                exe = root / 'bin' / name
                assert command(exe, '--version') == 'viberemote ' + expected
                capabilities = json.loads(command(exe, 'capabilities', '--json'))['data']
                assert capabilities['safetyDefaults']['fileSyncEnabled']
                assert capabilities['safetyDefaults']['gitWritesEnabled'] == target.endswith('-gnu')

        assert update(bootstrap, '--install-root', root, '--from', bundle, '--to', base,
                      '--commit', base_commit, '--yes')['activeVersion'] == base
        a, b = [root / 'bin' / name for name in bins]
        versions(base)
        start = (root / 'active').read_bytes()
        launchers = {n: release.digest(root / 'bin' / n) for n in bins}
        if next_version is None:
            result = update(a, '--online', '--yes')
            assert result['status'] == 'upToDate' and not result['installed']
            assert (root / 'active').read_bytes() == start
        else:
            check = update(a, '--check')
            assert check['latest'] == next_version and check['status'] == 'updateAvailable'
            assert (root / 'active').read_bytes() == start
            result = update(a, '--online', '--yes')
            assert result['activeVersion'] == next_version and result['status'] == 'upgraded' and result['installed']
            versions(next_version)
            active = (root / 'active').read_bytes()
            result = update(b, '--online', '--yes')
            assert result['status'] == 'upToDate' and not result['installed']
            assert (root / 'active').read_bytes() == active
            python = Path(sys.executable).resolve()
            path = python.parent
            if os.name != 'nt':
                path = temp / 'python-only'
                path.mkdir()
                (path / 'python3').symlink_to(python)
            offline = dict(env, PATH=str(path))
            offline.pop('GH_TOKEN', None)
            offline.pop('GITHUB_TOKEN', None)
            assert not shutil.which('gh', path=offline['PATH'])
            assert update(b, '--rollback', '--yes', override=offline)['activeVersion'] == base
            versions(base)
            assert (root / 'active').read_bytes() == start
        assert launchers == {n: release.digest(root / 'bin' / n) for n in bins}
        assert list(work.iterdir()) == [], 'unexpected business state'
    print(f'{target}: {base}' + (f' -> {next_version} -> {base}' if next_version else ' baseline accepted'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base', required=True)
    parser.add_argument('--base-commit', required=True)
    parser.add_argument('--next')
    parser.add_argument('--next-commit')
    args = parser.parse_args()
    assert bool(args.next) == bool(args.next_commit)
    smoke(args.base, args.next, args.base_commit, args.next_commit)
