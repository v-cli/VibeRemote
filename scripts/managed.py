"""Local, rehearsal-only managed VR transactions (embedded in both CLI binaries)."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
import zipfile

from release import (DOCS, TARGETS, bounded_read, digest, host_target, launcher_name,
                     require, unpack, verified_archive, verified_manifest)


def precedence(version):
    number = r'(0|[1-9][0-9]*)'
    ids = r'[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*'
    match = re.fullmatch(rf'{number}\.{number}\.{number}(?:-({ids}))?(?:\+{ids})?', version)
    require(match and len(version) <= 128, 'invalid SemVer')
    pre = match[4].split('.') if match[4] else []
    require(all(not (p.isdigit() and len(p) > 1 and p[0] == '0') for p in pre), 'invalid prerelease')
    return (*map(int, match.groups()[:3]), not pre,
            tuple((0, int(p)) if p.isdigit() else (1, p) for p in pre))


def physical(path):
    if os.name == 'nt' and re.match(r'^\\\\\?\\[A-Za-z]:\\', str(path)):
        path = Path(str(path)[4:])
    require(path.is_absolute() and '..' not in path.parts, 'expected absolute physical local path')
    if os.name == 'nt':
        import ctypes
        require(re.fullmatch(r'[A-Za-z]:', path.drive) and ctypes.windll.kernel32.GetDriveTypeW(path.anchor) == 3,
                'expected a local fixed drive')
    # A valid Windows path may contain 8.3 directory names. Check every existing
    # component for links before normalizing those names for receipt comparison.
    for part in (*reversed(path.parents), path):
        try:
            info = part.lstat()
        except FileNotFoundError:
            break
        require(not stat.S_ISLNK(info.st_mode) and not getattr(info, 'st_file_attributes', 0) & 0x400,
                'links and reparse points are not allowed in the managed path')
    return path.resolve()


def directory(path, private=False):
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and not getattr(info, 'st_file_attributes', 0) & 0x400,
            f'not a physical directory: {path.name}')
    if private and os.name != 'nt':
        require(info.st_uid == os.geteuid() and not info.st_mode & 0o077, 'root must be private and owned')
    return path


def files(target):
    return TARGETS[target][0] + DOCS + (launcher_name(target),)


def hashes(parent, names):
    return {name: digest(parent / name) for name in names}


def record(root, target):
    return dict(schema=1, product='vr', policy='rehearsal-main', root=str(root), target=target,
                launchers=hashes(directory(root / 'bin'), TARGETS[target][0]))


def check_receipt(root, target):
    directory(root, private=True)
    directory(root / 'versions')
    require(json.loads(bounded_read(root / 'receipt.json', 65536)) == record(root, target),
            'not this managed VR installation or launcher changed')


def generation(root, version, target):
    precedence(version)
    dest = directory(root / 'versions' / version)
    require({p.name for p in dest.iterdir()} == set(files(target)) | {'hashes.json'},
            'unexpected version files')
    found = hashes(dest, files(target))
    require(found == json.loads(bounded_read(dest / 'hashes.json', 65536)), 'installed generation changed')
    return found


def active(root):
    versions = bounded_read(root / 'active', 512).decode('ascii').splitlines()
    require(1 <= len(versions) <= 2 and len(set(versions)) == len(versions), 'invalid active record')
    for version in versions:
        precedence(version)
    return versions


def switch(root, versions):
    path = None
    try:
        with tempfile.NamedTemporaryFile(dir=root, delete=False) as stream:
            path = Path(stream.name)
            stream.write(('\n'.join(versions) + '\n').encode('ascii'))
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(path, root / 'active')
    finally:
        if path is not None:
            path.unlink(missing_ok=True)


@contextmanager
def locked(root):
    from release import regular
    with regular(root / 'update.lock').open('r+b') as stream:
        if os.name == 'nt':
            import msvcrt
            msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(stream.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def smoke(path, version, target):
    for name in TARGETS[target][0]:
        out = subprocess.check_output([str(path / name), '--version'], cwd=path, text=True, timeout=15)
        require(out.strip() == 'viberemote ' + version, 'staged executable reports the wrong version')


def stage(a, temporary, target):
    assets = verified_manifest(a.bundle, a.version, a.commit, True, temporary, managed=True)
    archive = verified_archive(a.bundle, temporary, assets[target])
    dest = temporary / 'payload'
    dest.mkdir()
    unpack(archive, dest, target, managed=True)
    if os.name != 'nt':
        for name in TARGETS[target][0] + (launcher_name(target),):
            (dest / name).chmod(0o755)
    smoke(dest, a.version, target)
    found = hashes(dest, files(target))
    (dest / 'hashes.json').write_text(json.dumps(found), encoding='utf-8')
    return dest, found


def install(a, root, target):
    directory(root.parent)
    require(not os.path.lexists(root), 'installation requires a NEW directory')
    precedence(a.version)
    with tempfile.TemporaryDirectory(dir=root.parent, prefix='.vr-stage-') as staging:
        dest, _ = stage(a, Path(staging), target)
        # Exclusive creation; a failed transaction cannot take over an existing directory.
        root.mkdir(mode=0o700)
        try:
            (root / 'versions').mkdir()
            (root / 'bin').mkdir()
            (root / 'update.lock').write_bytes(b'0')
            for name in TARGETS[target][0]:
                shutil.copy2(dest / launcher_name(target), root / 'bin' / name)
            (root / 'receipt.json').write_text(json.dumps(record(root, target)), encoding='utf-8')
            dest.rename(root / 'versions' / a.version)
            switch(root, [a.version])
        except OSError:
            shutil.rmtree(root)
            raise


def apply(a):
    root = physical(a.root)
    target = host_target()
    if a.action == 'install':
        install(a, root, target)
        return a.version
    check_receipt(root, target)
    with locked(root):
        check_receipt(root, target)
        versions = active(root)
        running = physical(a.running)
        require(running.name in TARGETS[target][0] and running.parent == root / 'versions' / versions[0],
                'not the active managed VR executable')
        generation(root, versions[0], target)
        if a.action == 'rollback':
            require(len(versions) == 2, 'no previous generation')
            previous = versions[1]
            generation(root, previous, target)
            smoke(root / 'versions' / previous, previous, target)
            switch(root, [previous])
            return previous
        next_v = precedence(a.version)
        current = precedence(versions[0])
        require(next_v > current and (not current[3] or next_v[3]), 'upgrade needs a newer version on this channel')
        with tempfile.TemporaryDirectory(dir=root / 'versions', prefix='.vr-stage-') as staging:
            dest, found = stage(a, Path(staging), target)
            final = root / 'versions' / a.version
            if os.path.lexists(final):
                require(generation(root, a.version, target) == found, 'existing generation differs')
            else:
                dest.rename(final)
            switch(root, [a.version, versions[0]])
        return a.version


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('install', 'upgrade', 'rollback'))
    parser.add_argument('--root', type=Path, required=True)
    parser.add_argument('--running', type=Path)
    parser.add_argument('--bundle', type=Path)
    parser.add_argument('--version')
    parser.add_argument('--commit')
    a = parser.parse_args()
    if a.action != 'rollback' and not (a.bundle and a.version and a.commit):
        parser.error('missing signed bundle, version or commit')
    if a.action != 'install' and a.running is None:
        parser.error('not a managed executable')
    try:
        print(apply(a))
    except (OSError, ValueError, KeyError, EOFError, subprocess.SubprocessError, tarfile.TarError, zipfile.BadZipFile) as err:
        parser.exit(1, f'VR managed operation refused: {err}\n')


if __name__ == '__main__':
    main()
