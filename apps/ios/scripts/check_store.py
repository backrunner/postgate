"""Audit a local iOS archive or the .app from an exported IPA. Never uploads."""
import argparse
import pathlib
import plistlib
import re
import subprocess
import sys
import urllib.request

root = pathlib.Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('product', type=pathlib.Path)
parser.add_argument('--distribution', action='store_true',
                    help='Also require App Store signing and matching published support/privacy pages')
args = parser.parse_args()
app = args.product
if app.suffix == '.xcarchive':
    app = app / 'Products/Applications/PostGate.app'
if not (app / 'Info.plist').exists():
    sys.exit('Expected a PostGate.xcarchive or PostGate.app.')
errors = []


def check(condition, message):
    if not condition:
        errors.append(message)


def run(*command):
    return subprocess.check_output(command, stderr=subprocess.DEVNULL)


def manifest(path, reasons):
    if not path.exists():
        errors.append(f'Missing manifest in {path.parent.name}')
        return
    data = plistlib.loads(path.read_bytes())
    check(data.get('NSPrivacyTracking') is False and not data.get('NSPrivacyTrackingDomains'),
          f'Review tracking disclosures for {path.parent.name}')
    check(data.get('NSPrivacyCollectedDataTypes') == [], f'Review data use in {path.parent.name}')
    actual = {reason for api in data.get('NSPrivacyAccessedAPITypes', [])
              for reason in api.get('NSPrivacyAccessedAPITypeReasons', [])}
    check(actual == reasons, f'Check required reasons for {path.parent.name}: {actual}')


info = plistlib.loads((app / 'Info.plist').read_bytes())
shared = app / 'Frameworks/PostGateShared.framework'
print('Checking', info['CFBundleIdentifier'], info['CFBundleShortVersionString'],
      'build', info['CFBundleVersion'], info['DTSDKName'])
check(info['CFBundleIdentifier'] == 'com.postgate.ios', 'Unexpected bundle identifier')
check(info['CFBundleSupportedPlatforms'] == ['iPhoneOS'], 'Device build required')
check(int(info['DTXcode']) >= 2600 and int(info['DTPlatformVersion'].split('.')[0]) >= 26, 'Update Xcode and SDK')
check(set(info['UIDeviceFamily']) == {1, 2}, 'Confirm iPhone and iPad support')
check(info.get('ITSAppUsesNonExemptEncryption') is False, 'Re-evaluate encryption disclosure')
check(info.get('NSAppTransportSecurity') == {'NSAllowsLocalNetworking': True}, 'Unexpected transport settings')
check(bool(info.get('NSLocalNetworkUsageDescription')), 'Explain local network access')
for key in ['CFBundleIcons', 'CFBundleIcons~ipad']:
    check(info.get(key, {}).get('CFBundlePrimaryIcon', {}).get('CFBundleIconName') == 'AppIcon', f'Missing {key}')
for pattern in ['*.appex', '*.xctest', '*.mobileconfig', '*.pem', '*.p12', '*.key']:
    check(not any(app.rglob(pattern)), f'Unexpected file in bundle matching {pattern}')
for resource in ['Privacy.txt', 'Support.txt', 'Licenses.txt', 'Example.har']:
    check((app / resource).is_file() and
          (app / resource).read_bytes() == (root / 'PostGate/Resources' / resource).read_bytes(),
          f'Stale or missing resource {resource}')
manifest(app / 'PrivacyInfo.xcprivacy', {'CA92.1'})
manifest(shared / 'PrivacyInfo.xcprivacy', {'C617.1'})
manifest(app / 'GRDB_GRDB.bundle/PrivacyInfo.xcprivacy', set())
for binary in [app / 'PostGate', shared / 'PostGateShared']:
    check(run('lipo', '-archs', binary).strip() == b'arm64', f'Unexpected architecture in {binary.name}')
    dependencies = run('otool', '-L', binary)
    check(not re.search(rb'NetworkExtension|CloudKit|libcrypto|libssl|PrivateFrameworks', dependencies),
          f'Review linked dependencies in {binary.name}')
    check(not re.search(rb'postgate_generate_certificate|POSTGATE_TEST_SESSION|PayloadContent|\.mobileconfig|ring_core_',
                        binary.read_bytes()), f'Unexpected development code in {binary.name}')
    imports = set(run('nm', '-u', binary).splitlines())
    check(not imports.intersection({b'_stat', b'_lstat', b'_mach_absolute_time', b'_statfs', b'_getattrlist'}),
          f'Review new required reason API in {binary.name}')
    if b'_fstat' in imports:
        check(binary.parent == shared, 'Review file metadata usage in main app')

if args.distribution:
    try:
        run('codesign', '--verify', '--deep', '--strict', app)
        signed = plistlib.loads(run('codesign', '-d', '--entitlements', ':-', app))
        profile = plistlib.loads(run('security', 'cms', '-D', '-i', app / 'embedded.mobileprovision'))
        check(not profile.get('ProvisionedDevices') and not profile.get('ProvisionsAllDevices'),
              'Requires App Store distribution profile')
        check(not signed.get('get-task-allow') and signed.get('beta-reports-active'),
              'Check signing type for TestFlight or App Store')
        check(signed.get('application-identifier', '').endswith('.com.postgate.ios'), 'Application ID mismatch')
        check(signed.get('com.apple.security.application-groups') == ['group.com.postgate.ios'], 'App Group mismatch')
        check(not any('networkextension' in key or 'icloud' in key for key in signed),
              'Unexpected extension or cloud entitlement')
    except (OSError, ValueError, plistlib.InvalidFileException, subprocess.CalledProcessError):
        errors.append('Valid App Store signature and provisioning profile required')
    for slug in ['privacy', 'support']:
        url = 'https://postgate.alkinum.io/ios/' + slug
        try:
            request = urllib.request.Request(url, headers={'User-Agent': 'PostGate-Release-Check/1.0'})
            with urllib.request.urlopen(request, timeout=15) as response:
                check(response.geturl().startswith('https://') and response.status == 200 and
                      response.read(100000) == (root.parent / f'docs/static/ios/{slug}.html').read_bytes(),
                      f'Published content mismatch at {url}')
        except OSError as error:
            errors.append(f'{url} unavailable: {error}')
else:
    print('Static checks only. Signing and published URLs require --distribution.')
for error in errors:
    print('FAIL', error)
if errors:
    sys.exit(1)
print('Local checks passed. App Store Connect validation and review are separate.')
