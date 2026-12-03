"""Verify and install the candidate on a native runner, then smoke both installed entries."""
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

import release


def run(bin_path, work, env, *args):
    return subprocess.run([str(bin_path), *args], cwd=work, env=env, check=False,
                          capture_output=True, text=True, encoding='utf-8', timeout=15)


def smoke(directory, version, commit):
    target = release.host_target()
    with tempfile.TemporaryDirectory(prefix='vr candidate ') as tmp:
        root = Path(tmp)
        install = root / 'installed bins'
        work = root / 'outside a project'
        work.mkdir()
        release.verify(directory, version, commit, True, install)
        bins = release.TARGETS[target][0]
        expected = set(bins + release.DOCS)
        assert {p.name for p in install.iterdir()} == expected
        before = {p.name: release.digest(p) for p in install.iterdir()}
        try:
            release.verify(directory, version, commit, True, install)
        except FileExistsError:
            pass
        else:
            raise AssertionError('installer overwrote its destination')
        assert {p.name: release.digest(p) for p in install.iterdir()} == before
        env = os.environ.copy()
        env.update(PATH='', VIBEREMOTE_HOME=str(work / 'unexpected-state'), VIBE_HOME=str(work / 'legacy'))
        for name in bins:
            bin_path = install / name
            out = run(bin_path, work, env, '--version')
            assert (out.returncode, out.stdout.strip(), out.stderr) == (0, f'viberemote {version}', '')
            out = run(bin_path, work, env, 'capabilities', '--json')
            cap = json.loads(out.stdout)
            assert out.returncode == 0 and not out.stderr and cap['ok'] and cap['protocolVersion'] == '2.0'
            assert cap['toolVersion'] == version
            safe = cap['data']['safetyDefaults']
            assert safe['fileSyncEnabled'] and safe['gitWritesEnabled'] == target.endswith('-gnu')
            commands = {item['name']: item for item in cap['data']['commands']}
            assert commands['update']['readOnly'] and commands['update']['requiresNetwork']
            assert ('git.apply' in commands) == target.endswith('-gnu')
            out = run(bin_path, work, env, 'update', '--json')
            assert out.returncode == 1 and not out.stderr
            assert json.loads(out.stdout)['error']['code'] == 'INVALID_ARGUMENT'
        assert not list(work.iterdir()), 'offline smoke created project/state data'
    print(f'Verified and smoke-tested {target}: {", ".join(bins)}')


if __name__ == '__main__':
    smoke(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
