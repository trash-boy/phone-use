"""Check Phone Use public identity separately from inherited licenses and compatibility.

Run offline with python3 -I tests/check_identity.py. Pass --web-dist console/dist
or --debian-docs /usr/share/doc/phone-use to check the actual shipped files.
"""
import argparse
import gzip
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
OLD = re.compile(rb"iphone[-_ ]control|\bderrors\b", re.I)
OLD_SETTING = re.compile(rb"\bICTL_[A-Z][A-Z0-9_]*\b")
DEFAULT_LABEL = 'io.github.trash-boy.phone-use'
NOTICES = ('2026 Phone Use contributors', '2026 iphone-control contributors')


def public_files():
    # Do not scan private local configuration, generated dependencies, historical
    # reports or third-party license text as if they were product branding.
    paths = subprocess.check_output([
        'git', 'ls-files', '-z', '--', 'README*.md', 'CONTRIBUTING.md', 'SECURITY.md',
        'website', 'skills', 'console/README.md', 'console/index.html', 'console/web',
        'console/wasm/src', 'console/scripts', 'console/Dockerfile', 'docker',
        'compose.yaml', 'console/compose.yaml', '.github/workflows', 'install.sh',
        'packaging/homebrew', 'deploy/deb', 'deploy/*.service', 'docs/architecture.md',
        'docs/tools.md', 'docs/viewer-console.md', 'docs/v2-browser-stack.md',
    ], cwd=ROOT).decode().split('\0')
    for path in filter(None, paths):
        p = ROOT / path
        if p.is_file() and p.suffix.lower() not in {'.png', '.jpg', '.webp', '.mp4', '.woff2', '.lock'}:
            yield p
    for name in ('.env.example', 'console/.env.example', 'packaging/env.example'):
        yield ROOT / name


def notices(text, source):
    for notice in NOTICES:
        if notice not in text:
            yield f'{source}: missing copyright notice for {notice}'
    for phrase in ('Permission is hereby granted', 'The above copyright notice', 'THE SOFTWARE IS PROVIDED'):
        if phrase not in text:
            yield f'{source}: missing MIT license text: {phrase}'


def check_sources():
    for p in public_files():
        data = p.read_bytes()
        if OLD.search(data):
            yield f'{p.relative_to(ROOT)}: legacy brand in public content'
        if p.name.endswith('env.example') and OLD_SETTING.search(data):
            yield f'{p.relative_to(ROOT)}: legacy setting in new configuration template'
    for p in (ROOT / 'Cargo.toml', *[ROOT / d / 'Cargo.toml' for d in ('apps/cli', 'apps/gateway', 'apps/node')]):
        for line in p.read_bytes().splitlines():
            if not line.startswith(b'copyright = ') and OLD.search(line):
                yield f'{p.relative_to(ROOT)}: legacy package identity'
    for path in ('apps/cli/src/service.rs', 'packaging/installer.py'):
        text = (ROOT / path).read_text()
        if not re.search(r'(?m)^(?:pub const )?LABEL(?:: &str)? = "' + re.escape(DEFAULT_LABEL) + r'";?$', text):
            yield f'{path}: incorrect default service label'
    cli = (ROOT / 'apps/cli/Cargo.toml').read_text().split('[package.metadata.deb]', 1)[-1]
    copyright_line = next((line for line in cli.splitlines() if line.startswith('copyright = ')), '')
    if not all(n in copyright_line for n in NOTICES) or 'license-file = ["../../LICENSE", "0"]' not in cli:
        yield 'apps/cli/Cargo.toml: Debian copyright or license file is incomplete'
    yield from notices((ROOT / 'LICENSE').read_text(), 'LICENSE')
    if 'https://github.com/Derrors/iphone-control' not in (ROOT / 'THIRD_PARTY.md').read_text():
        yield 'THIRD_PARTY.md: missing upstream attribution'


def check_web(dist):
    assets = [dist / 'index.html', *(dist / 'assets').rglob('*')]
    files = [p for p in assets if p.is_file()]
    if dist / 'index.html' not in files or not {'.wasm', '.js'} <= {p.suffix for p in files}:
        yield f'{dist}: incomplete web build'
    for p in files:
        if p.suffix in {'.js', '.html', '.css', '.wasm'} and (OLD.search(p.name.encode()) or OLD.search(p.read_bytes())):
            yield f'{p}: legacy brand in web output'


def check_debian(directory):
    for name in ('copyright', 'THIRD_PARTY.md'):
        path = directory / name
        try:
            if path.is_file():
                text = path.read_text(encoding='utf-8')
            else:
                with gzip.open(directory / (name + '.gz'), 'rt', encoding='utf-8') as f:
                    text = f.read()
        except (OSError, EOFError, UnicodeError) as error:
            yield f'Debian package: cannot read {name}: {error}'
            continue
        if name == 'copyright':
            yield from notices(text, 'Debian copyright')
        elif 'https://github.com/Derrors/iphone-control' not in text:
            yield 'Debian package: missing third-party notice'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--web-dist', type=Path)
    parser.add_argument('--debian-docs', type=Path)
    args = parser.parse_args()
    errors = list(check_sources())
    if args.web_dist:
        errors.extend(check_web(args.web_dist))
    if args.debian_docs:
        errors.extend(check_debian(args.debian_docs))
    for error in errors:
        print(error, file=sys.stderr)
    print(f'Phone Use identity and license checks: {len(errors)} violations')
    return int(bool(errors))


if __name__ == '__main__':
    sys.exit(main())
