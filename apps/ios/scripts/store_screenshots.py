"""Copy native XCTest attachments into App Store slots without resizing or editing."""
import argparse
import json
from pathlib import Path
from shutil import copyfile
import subprocess
from tempfile import TemporaryDirectory

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('result', type=Path)
parser.add_argument('output', type=Path)
args = parser.parse_args()
summary = json.loads(subprocess.check_output([
    'xcrun', 'xcresulttool', 'get', 'test-results', 'summary', '--path', args.result,
]))
if summary.get('result') != 'Passed' or summary.get('skippedTests') or summary.get('runtimeWarnings'):
    raise SystemExit('Use a passing simulator result without skipped tests or runtime warnings.')
slots = {(1206, 2622): 'iPhone', (1179, 2556): 'iPhone', (2064, 2752): 'iPad', (2048, 2732): 'iPad'}
names = ['Requests', 'Response', 'Draft', 'Destination']
with TemporaryDirectory() as temporary:
    directory = Path(temporary) / 'screens'
    subprocess.run(['xcrun', 'xcresulttool', 'export', 'attachments', '--path', args.result,
                    '--output-path', directory, '--filter', '*.png'], check=True, stdout=subprocess.DEVNULL)
    images = {}
    for test in json.loads((directory / 'manifest.json').read_text()):
        for attachment in test['attachments']:
            name = attachment['suggestedHumanReadableName'].split('_')[0]
            if name not in names:
                continue
            file = directory / attachment['exportedFileName']
            data = subprocess.check_output(['sips', '-g', 'pixelWidth', '-g', 'pixelHeight', '-g', 'hasAlpha', file],
                                           text=True)
            fields = dict(line.strip().split(': ', 1) for line in data.splitlines() if ': ' in line)
            size = (int(fields['pixelWidth']), int(fields['pixelHeight']))
            if size not in slots or fields['hasAlpha'] != 'no':
                raise SystemExit(f'Check screenshot resolution or transparency in {name} at {size}.')
            slot = slots[size]
            if (slot, name) in images:
                raise SystemExit(f'Duplicate {slot} {name}')
            images[slot, name] = file
    for slot in set(slots.values()):
        if any((slot, name) not in images for name in names):
            raise SystemExit(f'Incomplete screenshot set for {slot}')
    for (slot, name), source in images.items():
        destination = args.output / 'en-US' / slot / f'{names.index(name)+1:02}-{name}.png'
        destination.parent.mkdir(parents=True, exist_ok=True)
        copyfile(source, destination)
        print(destination)
