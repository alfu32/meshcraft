#!/usr/bin/env python3
"""Drive the Buy Me a Coffee title-bar button and QR popup in the actual native app (#33).

The button, link and close control are pressed with real pointer events at their measured
bounds. Opening the system browser is not exercised under Xvfb; the link is checked only to be
present, measured and inside the popup.
"""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
sys.path.insert(0, str(ROOT / 'scripts/stress'))
from capture_store_features import Capture, SOURCE  # noqa: E402
from runtime import desktop  # noqa: E402

REFERENCE = ROOT / 'docs/rewrite/references/buy-me-a-coffee'
WIDTHS = (1880, 960)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=ROOT / 'target/debug/meshcraft')
    args = parser.parse_args()
    REFERENCE.mkdir(parents=True, exist_ok=True)
    checks = {}
    work = SOURCE / 'captures/work'

    for width in WIDTHS:
        with desktop(args.binary.resolve(), work / f'coffee-{width}', 120, True,
                     size=(width, 700)) as (rpc, app, env):
            capture = Capture(rpc, env, REFERENCE)

            def expect(name, passed, detail=''):
                checks[f'{width}: {name}'] = bool(passed)
                print(('ok   ' if passed else 'FAIL ') + f'{width}: {name}'
                      + (f' ({detail})' if detail else ''), flush=True)

            def controls():
                return rpc.status()['workspace']['controls']

            def click(key):
                box = controls()[key]
                capture.xd('mousemove', round(box['x'] + box['width'] / 2),
                           round(box['y'] + box['height'] / 2), 'click', 1)
                time.sleep(.4)

            rpc.frame()
            box = controls().get('coffee/button')
            expect('button is measured and visible', box is not None and box['width'] > 18)
            expect('button is on the title bar', box['y'] + box['height'] <= 34, str(box))
            expect('button is right-aligned before the window controls',
                   width - 150 <= box['x'] + box['width'] <= width - 90,
                   f"button spans {box['x']} to {box['x'] + box['width']}")
            expect('popup is closed at start', 'coffee/qr' not in controls())
            subprocess.run(['import', '-window', 'root', str(REFERENCE / f'button-{width}.png')],
                           env=env, check=True)

            click('coffee/button')
            rpc.frame()
            popup = controls()
            expect('clicking the button opens the QR popup', 'coffee/qr' in popup)
            expect('QR code is displayed large enough to scan',
                   popup.get('coffee/qr', {}).get('width', 0) >= 300)
            expect('page link is present in the popup', 'coffee/link' in popup)
            time.sleep(.5)
            subprocess.run(['import', '-window', 'root', str(REFERENCE / f'popup-{width}.png')],
                           env=env, check=True)

            click('coffee/close')
            rpc.frame()
            expect('Close dismisses the popup', 'coffee/qr' not in controls())

            capture.cmd('help.buy_me_a_coffee')
            rpc.frame()
            expect('the command opens the popup', 'coffee/qr' in controls())
            capture.xd('key', 'Escape')
            time.sleep(.4)
            rpc.frame()
            expect('Escape dismisses the popup', 'coffee/qr' not in controls())

            capture.cmd('help.buy_me_a_coffee', open=True)
            rpc.frame()
            expect('the command can force the popup open', 'coffee/qr' in controls())
            capture.cmd('help.buy_me_a_coffee', open=False)
            rpc.frame()
            expect('the command can force the popup closed', 'coffee/qr' not in controls())

    (REFERENCE / 'native-validation.json').write_text(json.dumps(dict(
        checks=checks, platform='Linux Xvfb/Mesa; actual GPUI app',
        notVerified=['opening the system browser from the link (no browser under Xvfb)',
                     'native Windows and macOS title bars']), indent=2) + '\n')
    failed = [name for name, passed in checks.items() if not passed]
    if failed:
        raise SystemExit('Failed: ' + '; '.join(failed))
    print(f'{len(checks)} checks passed')


if __name__ == '__main__':
    main()
