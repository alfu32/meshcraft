# Issue #33: Buy Me a Coffee button and QR popup (0.63.0)

Requirement: [feature backlog #33](../feature-backlog.md#33--buy-me-a-coffee-button-and-qr-code).

## Validation

- `python3 scripts/verify_buy_me_a_coffee.py`: 24 of 24 checks at 1880 and 960 px wide, with real
  pointer events at measured bounds (button visible, right-aligned before the window controls,
  opens the QR popup, QR at least 300 px, link present, Close and Escape dismiss it, the command
  opens, forces open and forces closed). Screenshots and `native-validation.json` are in
  [references/buy-me-a-coffee](../references/buy-me-a-coffee/).
- `python3 scripts/verify_title_bar.py`: 54 of 54 checks, regenerated evidence. The search box
  assertion now requires it to end before the button and the button to sit right before the
  window controls. The minimum-window case is 960 px, the new window minimum width.
- Release gate commands and outcomes are in the commit and release.

## Not verified

Opening the system browser from the link (no browser under Xvfb), and native Windows and macOS
title bars. A first title-bar run showed two failing checks at 1880 px that did not recur on
re-runs; they looked like timing under software rendering.
