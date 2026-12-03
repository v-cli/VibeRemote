"""Exercise both installed entry points using real official rehearsal attestations."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import release


def smoke(bootstrap, base, next_dir, first, second, sha):
    bins = release.TARGETS[release.host_target()][0]
    with tempfile.TemporaryDirectory(prefix='vr managed smoke ') as tmp:
        temp = Path(tmp)
        root = temp / 'installed root'
        work = temp / 'projectless work'
        work.mkdir()
        state = work / 'state'
        env = dict(os.environ, VIBEREMOTE_HOME=str(state), VIBE_HOME=str(work / 'legacy'))
        python = Path(sys.executable).resolve()
        python_only = python.parent
        if os.name != 'nt':
            python_only = temp / 'python only'
            python_only.mkdir()
            (python_only / 'python3').symlink_to(python)
        offline = dict(env, PATH=str(python_only))
        # Rollback is exercised without gh available on PATH.
        assert shutil.which('gh', path=offline['PATH']) is None

        def update(exe, *args, ok=True, local_env=env):
            p = subprocess.run([str(exe), 'update', '--json', *map(str, args)], cwd=work, env=local_env,
                               capture_output=True, text=True, encoding='utf-8', timeout=150)
            assert p.returncode == (0 if ok else 1) and not p.stderr, (p.returncode, p.stdout, p.stderr)
            result = json.loads(p.stdout)
            assert result['protocolVersion'] == '2.0' and result['ok'] == ok
            if not ok:
                assert result['error']['code'] == 'MANAGED_UPDATE_REFUSED', result
            return result['data']

        def bundle(path, version, commit=sha):
            return ('--from', path, '--to', version, '--commit', commit, '--rehearsal', '--yes')

        def version_is(version):
            for name in bins:
                out = subprocess.check_output([str(root / 'bin' / name), '--version'], cwd=work, env=offline, text=True)
                assert out.strip() == 'viberemote ' + version

        def snapshot():
            return ((root / 'active').read_bytes(), (root / 'receipt.json').read_bytes(),
                    {n: release.digest(root / 'bin' / n) for n in bins})

        update(bootstrap, *bundle(base, first), ok=False)
        assert update(bootstrap, '--install-root', root, *bundle(base, first))['activeVersion'] == first
        initial = snapshot()
        version_is(first)
        update(bootstrap, '--install-root', root, *bundle(base, first), ok=False)
        assert snapshot() == initial
        a, b = [root / 'bin' / name for name in bins]
        update(a, '--online', '--yes', ok=False, local_env=offline)
        update(a, *bundle(next_dir, second, '0' * 40), ok=False)
        damaged = temp / 'damaged'
        shutil.copytree(next_dir, damaged)
        archive = damaged / release.filename(second, release.host_target(), managed=True)
        with archive.open('r+b') as stream:
            byte = stream.read(1)
            stream.seek(0)
            stream.write(bytes([byte[0] ^ 1]))
        update(a, *bundle(damaged, second), ok=False)
        assert snapshot() == initial
        assert update(b, *bundle(next_dir, second))['activeVersion'] == second
        version_is(second)
        upgraded = snapshot()
        assert upgraded[0] != initial[0] and upgraded[1:] == initial[1:]
        update(root / 'versions' / first / bins[0], '--rollback', '--rehearsal', '--yes', ok=False)
        update(a, *bundle(base, first), ok=False)
        assert snapshot() == upgraded
        assert update(a, '--rollback', '--rehearsal', '--yes', local_env=offline)['activeVersion'] == first
        version_is(first)
        assert snapshot() == initial
        update(b, '--rollback', '--rehearsal', '--yes', ok=False, local_env=offline)
        assert not list(work.iterdir()), 'update created business state'
    print(f'{release.host_target()}: both VR entries installed {first}, upgraded to {second}, rolled back')


if __name__ == '__main__':
    smoke(*map(lambda p: Path(p).resolve(), sys.argv[1:4]), *sys.argv[4:])
