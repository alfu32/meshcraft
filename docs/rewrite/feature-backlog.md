# Feature backlog

## #27 — Efficient shading for growing scenes

Source: [GitHub issue #27](https://github.com/alfu32/meshcraft/issues/27).
Status: **Planned**; related renderer integration work is tracked by T60.

Investigate whether raylib manages shadow-camera coverage as the authored model
grows. Record the actual division of responsibility between raylib and Meshcraft
before choosing an implementation.

The requested behavior is full-scene shadow coverage. If Meshcraft must manage
it, fit the directional light's frustum to the effective scene bounds and assess
spatially partitioned shadow maps for larger models. Objects spanning partitions
must participate in each relevant shadow pass. Treat the synthetic ground's
special representation explicitly.

The acceptance work must measure coverage and quality as scene bounds grow,
including transformed instances and objects spanning partitions. Existing GPU
instancing, selection optimizations and the T78 ground-depth fix do not establish
this feature's completion. Keep the issue open until its investigation and
resulting implementation are resolved.

## #32 — Extrusion vs Push/Pull, combined vs broken final surface

Source: [GitHub issue #32](https://github.com/alfu32/meshcraft/issues/32).
Status: **Implemented in 0.62.0** (extrusion family of three tools).

The pick workflow was one free-direction tool called Push/Pull. It is now three
tools over the same selected faces, reference pick and distance entry:

- **Extrude** (`tool.builtin.extrude`) keeps the previous workflow: pick a
  reference point and a direction/size point; the displacement may point
  anywhere.
- **Push/Pull** (`tool.builtin.push_pull`) takes its direction from the face
  normal (area-weighted mean of the selected faces). The pick point is the
  reference and the cursor only supplies a signed distance on the line parallel
  to the normal, read as the closest point of the view ray to that line so
  vertical pushes work from any view. Positive follows the side of the cursor,
  so the result never extrudes against the visible drag; Ctrl+N takes a signed
  distance on the cursor's side. Faces with different normals produce a
  **combined** surface: each top vertex moves along the miter of the incident
  offset planes (capped at four times the distance), so every top face stays
  parallel to its source face and the surface stays connected. A coplanar
  selection is identical to a normal Extrude.
- **Breakout** (`tool.builtin.push_pull_breakout`) gives the **broken** surface:
  every selected triangle becomes its own closed prism along its own normal,
  like the teeth of a cog wheel, and neighbours keep separate side walls.

Core operations are `offset_region` and `breakout_faces` beside `extrude_region`
in `meshcraft-core::operations::extrude`. Faces are first oriented to the shared
normal so inconsistent windings still move the same way. Not covered: a fourth
tool that grows every face radially around a cylinder axis; offsetting and
breakout already give the outward result for the common cases, so it stays
open for a follow-up.

