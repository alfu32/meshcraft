# Issue #32: Extrude, Push/Pull and Breakout (0.62.0)

Requirement: [feature backlog #32](../feature-backlog.md#32--extrusion-vs-pushpull-combined-vs-broken-final-surface),
spec [T04](../spec/modeling.md).

## Changes

- `meshcraft-core::operations::extrude`: `extrude_region` now shares one builder with the new
  `offset_region` (per-vertex miter along bisector planes, capped at 4x) and `breakout_faces`
  (one prism per triangle).
- Desktop: `Extrude` keeps the free-direction workflow; `Push/Pull` is normal-constrained and
  reads the closest point of the view ray to the normal line; `Breakout` is the broken surface.
  New commands `tool.builtin.extrude` and `tool.builtin.push_pull_breakout`, with icons, tool
  inventory rows and stress recipes.

## Validation

- `cargo test -p meshcraft-core --locked extrude`: 9 pass (coplanar offset equals extrusion,
  crease miter lies exactly at the offset distance from both planes, breakout prism counts).
- `cargo test -p meshcraft-desktop --lib --locked`: 454 pass, including Push/Pull ignoring an
  off-normal target while Extrude honors it, signed numeric distance on the pointer side, and
  Breakout creating 14 faces for a two-triangle square.
- `python3 scripts/stress/run.py --binary target/debug/meshcraft --tiers small --samples 1
  --only tool.builtin.push_pull tool.builtin.extrude tool.builtin.push_pull_breakout`: 3 passed
  in the real app over MCP.
- `python3 scripts/export_tool_inventory.py --check` and the icon generator were regenerated for
  300 commands. Full release-gate results are recorded in the commit/release notes.

## Not covered

No radial (cylinder-axis) variant. Tutorial recipes use vertical Push/Pull picks on horizontal
faces and were not re-recorded.
