"""VR portable candidate tools. Use a trusted checkout, not a script from an archive."""
import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path

REPO = 'v-cli/VibeRemote'
WORKFLOW = '.github/workflows/release.yml'
MANAGED_WORKFLOW = '.github/workflows/managed-rehearsal.yml'
FORMAL_WORKFLOW = '.github/workflows/managed-release.yml'
MAIN = 'refs/heads/main'
TARGETS = {
    'x86_64-unknown-linux-gnu': (('vr', 'viberemote'), '.tar.gz'),
    'x86_64-pc-windows-msvc': (('vr.exe', 'viberemote.exe'), '.zip'),
}
DOCS = ('LICENSE', 'README.md')
DIST = Path('dist')
LIMIT = 64 * 1024 * 1024


def require(condition, message):
    if not condition:
        raise ValueError(message)


def regular(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and not getattr(info, 'st_file_attributes', 0) & 0x400,
            f'expected a regular file: {path.name}')
    return path


def host_target():
    require(platform.machine().lower() in ('amd64', 'x86_64'), 'unsupported CPU')
    if platform.system() == 'Windows':
        return 'x86_64-pc-windows-msvc'
    if platform.system() == 'Linux' and platform.libc_ver()[0] == 'glibc':
        return 'x86_64-unknown-linux-gnu'
    raise ValueError('unsupported OS or ABI')


def version():
    meta = json.loads(subprocess.check_output([
        'cargo', 'metadata', '--no-deps', '--locked', '--format-version', '1',
    ]))
    pkg = next(p for p in meta['packages'] if p['name'] == 'viberemote')
    require({t['name'] for t in pkg['targets'] if t['kind'] == ['bin']} == {'vr', 'viberemote'},
            'Cargo bin inventory differs from the release allowlist')
    return pkg['version']


def launcher_name(target):
    return 'vr-launcher.exe' if target.endswith('-msvc') else 'vr-launcher'


def filename(ver, target, managed=False):
    product = 'vr-managed' if managed else 'vr'
    return f'{product}-{ver}-{target}{TARGETS[target][1]}'


def package(ver, target, managed=False):
    require(host_target() == target, 'package on the native target')
    bins, ext = TARGETS[target]
    files = [Path('target', target, 'release', b) for b in bins] + list(map(Path, DOCS))
    if managed:
        launcher = files[0].with_name(launcher_name(target))
        subprocess.run(['rustc', '--edition=2021', '-O', '--target', target, 'scripts/launcher.rs',
                        '-o', str(launcher)], check=True)
        files.append(launcher)
    for path in files:
        regular(path)
        require(0 < path.stat().st_size <= LIMIT, f'invalid input size: {path.name}')
    for bin_path in files[:len(bins)]:
        out = subprocess.check_output([str(bin_path.resolve()), '--version'], text=True, timeout=10)
        require(out.strip() == f'viberemote {ver}', 'built binary version differs from Cargo')
    DIST.mkdir(exist_ok=True)
    output = DIST / filename(ver, target, managed)
    if ext == '.zip':
        with zipfile.ZipFile(output, 'x', zipfile.ZIP_DEFLATED) as archive:
            for path in files:
                archive.write(path, path.name)
    else:
        with tarfile.open(output, 'x:gz') as archive:
            for path in files:
                archive.add(path, arcname=path.name, recursive=False)
    require(output.stat().st_size <= LIMIT, 'oversized archive')


def validate_expected(ver, commit):
    require(re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?', ver),
            'invalid expected version')
    require(re.fullmatch(r'[0-9a-f]{40}', commit), 'expected a full Git commit SHA')


def digest(path):
    sha = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            sha.update(block)
    return sha.hexdigest()


def inventory(ver, commit, managed=False):
    validate_expected(ver, commit)
    require(set(p.name for p in DIST.iterdir()) == {filename(ver, t, managed) for t in TARGETS},
            'dist does not contain exactly the expected target matrix')
    assets = {}
    for target, (bins, _) in TARGETS.items():
        path = regular(DIST / filename(ver, target, managed))
        size = path.stat().st_size
        require(0 < size <= LIMIT, f'invalid archive size: {path.name}')
        assets[target] = dict(file=path.name, bins=list(bins), bytes=size, sha256=digest(path))
    manifest = dict(schema=1, product='vr', version=ver, tag=f'v{ver}', commit=commit, assets=assets)
    if managed:
        manifest['layout'] = 'managed-v1'
    (DIST / 'release.json').write_bytes((json.dumps(manifest, indent=2) + '\n').encode())
    (DIST / 'SHA256SUMS').write_bytes(''.join(
        f'{item["sha256"]}  {item["file"]}\n' for item in assets.values()).encode())


def bounded_read(path, limit):
    with regular(path).open('rb') as stream:
        data = stream.read(limit + 1)
    require(0 < len(data) <= limit, f'invalid size: {path.name}')
    return data


def gh_cli():
    exe = 'gh.exe' if os.name == 'nt' else 'gh'
    for path in map(Path, os.get_exec_path()):
        if path.is_absolute() and path.resolve() != Path.cwd().resolve():
            candidate = path / exe
            if candidate.is_file() and os.access(candidate, os.X_OK):
                return candidate.resolve()
    raise ValueError('trusted GitHub CLI (gh) is required on PATH')


def verified_manifest(directory, ver, commit, rehearsal, stage, managed=False):
    validate_expected(ver, commit)
    ref = MAIN if rehearsal else f'refs/tags/v{ver}'
    workflow = (MANAGED_WORKFLOW if rehearsal else FORMAL_WORKFLOW) if managed else WORKFLOW
    raw = bounded_read(directory / 'release.json', 65536)
    subject = stage / 'release.json'
    bundle = stage / 'bundle.json'
    subject.write_bytes(raw)
    bundle.write_bytes(bounded_read(directory / 'release.json.sigstore.json', 1024 * 1024))
    subprocess.run([str(gh_cli()), 'attestation', 'verify', str(subject), '--bundle', str(bundle),
                    '--repo', REPO, '--hostname', 'github.com', '--cert-identity',
                    f'https://github.com/{REPO}/{workflow}@{ref}', '--source-ref', ref,
                    '--source-digest', commit, '--deny-self-hosted-runners',
                    '--cert-oidc-issuer', 'https://token.actions.githubusercontent.com',
                    '--predicate-type', 'https://slsa.dev/provenance/v1'], check=True, cwd=stage, timeout=90,
                   stdout=subprocess.DEVNULL if managed else None)
    manifest = json.loads(raw)
    require(isinstance(manifest, dict) and type(manifest.get('schema')) is int and manifest['schema'] == 1
            and (manifest.get('product'), manifest.get('version'), manifest.get('tag'), manifest.get('commit'))
            == ('vr', ver, f'v{ver}', commit), 'signed manifest does not match expected VR release')
    require(manifest.get('layout') == ('managed-v1' if managed else None), 'unexpected manifest layout')
    assets = manifest.get('assets')
    require(isinstance(assets, dict) and set(assets) == set(TARGETS), 'unexpected signed target matrix')
    for target, (bins, _) in TARGETS.items():
        entry = assets[target]
        require(isinstance(entry, dict) and entry.get('file') == filename(ver, target, managed)
                and entry.get('bins') == list(bins) and type(entry.get('bytes')) is int
                and 0 < entry['bytes'] <= LIMIT and isinstance(entry.get('sha256'), str)
                and re.fullmatch('[0-9a-f]{64}', entry['sha256']), f'invalid signed asset: {target}')
    return assets


def verified_archive(directory, stage, entry):
    archive = stage / entry['file']
    data = bounded_read(directory / archive.name, entry['bytes'])
    require(len(data) == entry['bytes'] and hashlib.sha256(data).hexdigest() == entry['sha256'],
            f'wrong size or SHA-256: {archive.name}')
    archive.write_bytes(data)
    return archive


def unpack(archive, stage, target, managed=False):
    bins, ext = TARGETS[target]
    expected = set(bins + DOCS + ((launcher_name(target),) if managed else ()))
    remaining = LIMIT

    def copy(name, size, stream):
        nonlocal remaining
        require(0 < size <= remaining, f'invalid member size: {name}')
        remaining -= size
        with stream, (stage / name).open('xb') as out:
            data = stream.read(size + 1)
            require(len(data) == size, f'invalid member length: {name}')
            out.write(data)

    if ext == '.zip':
        with zipfile.ZipFile(archive) as z:
            infos = z.infolist()
            require(len(infos) == len(expected) and {i.orig_filename for i in infos} == expected,
                    'unexpected ZIP inventory')
            for item in infos:
                require(stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG)
                        and not item.external_attr & 0x400, 'non-regular ZIP member')
                copy(item.filename, item.file_size, z.open(item))
    else:
        with tarfile.open(archive, 'r|gz') as tar:
            for item in tar:
                require(item.name in expected and item.type in (tarfile.REGTYPE, tarfile.AREGTYPE) and not item.sparse,
                        'unexpected tar member')
                expected.remove(item.name)
                copy(item.name, item.size, tar.extractfile(item))
            require(not expected, 'incomplete tar inventory')


def verify(directory, ver, commit, rehearsal=False, destination=None, managed=False):
    target = host_target() if destination is not None else None
    with tempfile.TemporaryDirectory(prefix='vr-portable-') as tmp:
        stage = Path(tmp)
        assets = verified_manifest(directory, ver, commit, rehearsal, stage, managed=managed)
        if destination is None:
            for entry in assets.values():
                verified_archive(directory, stage, entry)
            return
        archive = verified_archive(directory, stage, assets[target])
        unpack(archive, stage, target)
        # Refuse an existing directory (even empty), symlink or file. Never edit PATH.
        destination.mkdir()
        names = TARGETS[target][0] + DOCS
        made = []
        try:
            for name in names:
                path = destination / name
                with path.open('xb') as out, (stage / name).open('rb') as src:
                    made.append(path)
                    shutil.copyfileobj(src, out)
                if name in TARGETS[target][0] and target.endswith('-gnu'):
                    path.chmod(0o755)
        except OSError:
            for path in made:
                path.unlink()
            destination.rmdir()
            raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    sub.add_parser('version')
    package_args = sub.add_parser('package')
    package_args.add_argument('target', choices=TARGETS)
    package_args.add_argument('--managed', action='store_true')
    inventory_args = sub.add_parser('inventory')
    inventory_args.add_argument('--commit', required=True)
    inventory_args.add_argument('--managed', action='store_true')
    for name in ('verify', 'install-rehearsal'):
        command = sub.add_parser(name)
        command.add_argument('directory', type=Path)
        command.add_argument('--version', required=True, help='expected Cargo version from the trusted run')
        command.add_argument('--commit', required=True, help='trusted full GitHub run head SHA')
        if name == 'verify':
            command.add_argument('--rehearsal', action='store_true', help='require main instead of tag provenance')
            command.add_argument('--managed', action='store_true', help='verify the managed package matrix')
        else:
            command.add_argument('--into', type=Path, required=True, help='new directory in an existing parent you own')
    args = parser.parse_args()
    try:
        if args.command == 'version':
            print(version())
        elif args.command == 'package':
            package(version(), args.target, args.managed)
        elif args.command == 'inventory':
            inventory(version(), args.commit, args.managed)
        elif args.command == 'verify':
            verify(args.directory, args.version, args.commit, args.rehearsal, managed=args.managed)
        else:
            verify(args.directory, args.version, args.commit, True, args.into)
    except (OSError, ValueError, subprocess.SubprocessError, tarfile.TarError, zipfile.BadZipFile) as error:
        parser.exit(1, f'VR portable candidate: {error}\n')


if __name__ == '__main__':
    main()
