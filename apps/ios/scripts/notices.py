"""Refresh offline license texts from locked local dependencies."""
import json
from pathlib import Path
import subprocess
import sys

root = Path(__file__).resolve().parents[1]
licenses = {}


def include(name, source):
    text = source.read_text().strip()
    licenses.setdefault(text, []).append(name)


include('PostGate', root.parent.parent / 'LICENSE')
checkout = Path(sys.argv[1]) / 'SourcePackages/checkouts/GRDB.swift'
version = subprocess.check_output(['git', 'describe', '--tags', '--exact-match'], cwd=checkout, text=True).strip()
assert version == 'v7.11.1' or version == '7.11.1'
include('GRDB.swift ' + version, checkout / 'LICENSE')
metadata = json.loads(subprocess.check_output([
    'cargo', 'metadata', '--locked', '--format-version', '1', '--filter-platform', 'aarch64-apple-ios',
], cwd=root / 'PostGateCore'))
for package in sorted(metadata['packages'], key=lambda p: p['name']):
    if package['id'] == metadata['resolve']['root']:
        continue
    name = package['name'] + ' ' + package['version']
    directory = Path(package['manifest_path']).parent
    assert 'MIT' in package['license'] or package['license'] == 'Unicode-3.0', name
    mit = directory / 'LICENSE-MIT'
    include(name, mit if mit.exists() else directory / 'LICENSE')
    if 'AND Unicode-3.0' in package['license']:
        include(name, directory / 'LICENSE-UNICODE')
output = '\n\n---\n\n'.join(', '.join(names) + '\n' + text for text, names in licenses.items())
(root / 'PostGate/Resources/Licenses.txt').write_text(output + '\n')
