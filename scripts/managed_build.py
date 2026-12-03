"""Build/inventory two distinct rehearsal-only versions without changing tracked versions."""
import argparse
import os
from pathlib import Path
import re
import subprocess

import release


def pilot(base, slot):
    version = base.split('+', 1)[0]
    return version + ('.' if '-' in version else '-') + f'pilot.{slot}'


def build(target, slot):
    base = release.version()
    expected = pilot(base, slot)
    originals = {p: p.read_bytes() for p in map(Path, ('Cargo.toml', 'Cargo.lock'))}
    pattern = rb'(name = "viberemote"\r?\nversion = ")' + re.escape(base.encode()) + rb'(")'
    try:
        for path, content in originals.items():
            modified, count = re.subn(pattern, lambda match: match[1] + expected.encode() + match[2], content)
            release.require(count == 1, 'cannot identify the CLI version in ' + str(path))
            path.write_bytes(modified)
        release.require(release.version() == expected, 'unexpected pilot version')
        subprocess.run(['cargo', 'build', '--locked', '--release', '--bins', '--target', target], check=True)
        release.package(expected, target, managed=True)
    finally:
        for path, data in originals.items():
            path.write_bytes(data)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('action', choices=('build', 'inventory', 'version'))
    p.add_argument('slot', type=int, choices=(1, 2))
    p.add_argument('--target', choices=release.TARGETS)
    a = p.parse_args()
    if a.action == 'build':
        build(a.target, a.slot)
    else:
        version = pilot(release.version(), a.slot)
        if a.action == 'inventory':
            release.inventory(version, os.environ['GITHUB_SHA'], managed=True)
        print(version)


if __name__ == '__main__':
    main()
