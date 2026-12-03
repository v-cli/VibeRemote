"""Official VR release discovery and bounded downloads. No user-supplied URL or credentials."""
import json
from pathlib import Path
import re
import time
from urllib.error import URLError
from urllib.parse import quote, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from release import LIMIT, REPO, filename, require

API = f'https://api.github.com/repos/{REPO}'
WEB = f'https://github.com/{REPO}/releases/download'
CDN = {'release-assets.githubusercontent.com', 'objects.githubusercontent.com'}
MANIFEST = 'release.json'
BUNDLE = 'release.json.sigstore.json'


class Unavailable(Exception):
    pass


def valid_https(url):
    p = urlsplit(url)
    require(p.scheme == 'https' and p.hostname and p.username is None and p.password is None
            and p.port in (None, 443) and not p.fragment, 'invalid HTTPS release URL')
    return p


class Redirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, url):
        old, new = valid_https(req.full_url), valid_https(url)
        require(old.hostname == 'github.com' and old.path.startswith(f'/{REPO}/releases/download/')
                and new.hostname in CDN,
                'unexpected release redirect')
        # Only one hop, from a fixed product URL to an official asset CDN. No credentials.
        return Request(url, headers={'User-Agent': 'VR-managed-updater'})


class Remote:
    def __init__(self):
        self.end = time.monotonic() + 180
        self.opener = build_opener(ProxyHandler({}), Redirect())

    def remaining(self):
        remaining = self.end - time.monotonic()
        if remaining <= 0:
            raise Unavailable('official update request timed out')
        return remaining

    def receive(self, url, limit, dest=None, exact=False):
        headers = {'User-Agent': 'VR-managed-updater'}
        if valid_https(url).hostname == 'api.github.com':
            headers['Accept'] = 'application/vnd.github+json'
        try:
            with self.opener.open(Request(url, headers=headers), timeout=min(10, self.remaining())) as response:
                require(response.status == 200, 'unexpected release response')
                if response.length is not None:
                    require(response.length <= limit and (not exact or response.length == limit),
                            'unexpected release response size')
                if dest is None:
                    result = bytearray()
                    for block in self.blocks(response, limit):
                        result.extend(block)
                    return bytes(result)
                with dest.open('xb') as out:
                    for block in self.blocks(response, limit):
                        out.write(block)
                    require(not exact or out.tell() == limit, 'short release asset')
        except (URLError, TimeoutError, ConnectionError) as err:
            raise Unavailable('could not retrieve official release data') from err

    def blocks(self, response, limit):
        total = 0
        while True:
            self.remaining()
            block = response.read1(min(65536, limit + 1 - total))
            if not block:
                return
            total += len(block)
            require(total <= limit, 'official response exceeds size limit')
            yield block

    def api(self, suffix):
        return json.loads(self.receive(API + suffix, 2 * 1024 * 1024))


def tag_version(row, precedence, stable):
    require(isinstance(row, dict) and type(row.get('draft')) is bool and type(row.get('prerelease')) is bool
            and isinstance(row.get('tag_name'), str), 'invalid release listing')
    tag = row['tag_name']
    if row['draft'] or not tag.startswith('v') or (stable and row['prerelease']):
        return None
    try:
        order = precedence(tag[1:])
    except ValueError:
        return None
    return (order, tag[1:]) if not stable or order[3] else None


def candidate(remote, current, precedence):
    order = precedence(current)
    best = None
    for page in range(1, 11):
        rows = remote.api(f'/releases?per_page=30&page={page}')
        require(isinstance(rows, list) and len(rows) <= 30, 'invalid release page')
        for row in rows:
            item = tag_version(row, precedence, order[3])
            if item and (best is None or item[0] > best[0]):
                best = item
        if len(rows) < 30:
            if best is None:
                return None, 'noEligibleRelease'
            if best[0] <= order:
                return None, 'upToDate'
            return best[1], 'upgraded'
    raise ValueError('official release listing exceeds scan limit')


def git_object(value):
    require(isinstance(value, dict) and value.get('type') in ('tag', 'commit')
            and isinstance(value.get('sha'), str) and re.fullmatch('[0-9a-f]{40}', value['sha']),
            'expected a tag or commit object')
    return value['type'], value['sha']


def commit_for(remote, tag):
    ref = remote.api('/git/ref/tags/' + quote(tag, safe=''))
    require(isinstance(ref, dict) and ref.get('ref') == 'refs/tags/' + tag, 'tag ref mismatch')
    obj = ref.get('object')
    seen = set()
    for _ in range(6):
        kind, sha = git_object(obj)
        if kind == 'commit':
            return sha
        require(sha not in seen, 'tag cycle')
        seen.add(sha)
        data = remote.api('/git/tags/' + sha)
        require(isinstance(data, dict) and data.get('sha') == sha, 'tag object mismatch')
        obj = data.get('object')
    raise ValueError('too many nested tag objects')


def prepare(remote, version, target, precedence, current):
    tag = 'v' + version
    encoded = quote(tag, safe='')
    row = remote.api('/releases/tags/' + encoded)
    ver = tag_version(row, precedence, precedence(current)[3])
    require(ver is not None and ver[1] == version, 'release no longer matches the selected tag')
    names = (MANIFEST, BUNDLE, filename(version, target, managed=True))
    assets = row.get('assets')
    require(isinstance(assets, list) and len(assets) <= 100, 'invalid official release assets')
    for name in names:
        matched = [a for a in assets if isinstance(a, dict) and a.get('name') == name]
        require(len(matched) == 1 and matched[0].get('state') == 'uploaded', f'missing release asset: {name}')
    return f'{WEB}/{encoded}/', commit_for(remote, tag)


def fetch_metadata(remote, base, directory):
    remote.receive(base + MANIFEST, 65536, Path(directory) / MANIFEST)
    remote.receive(base + BUNDLE, 1024 * 1024, Path(directory) / BUNDLE)


def fetch_archive(remote, base, directory, entry):
    require(0 < entry['bytes'] <= LIMIT, 'archive exceeds size limit')
    remote.receive(base + quote(entry['file'], safe=''), entry['bytes'],
                   Path(directory) / entry['file'], exact=True)
