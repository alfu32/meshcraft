# Meshcraft application icon

A grey isometric cube with one orange face pulled out represents direct mesh
editing. It is an original flat vector design (`meshcraft.svg`, the source),
rasterised to the master PNG and mechanically resized for desktop packaging. It is
distributed under the repository's MIT OR Apache-2.0 license.

- `meshcraft.png`: transparent 1254 × 1254 RGBA master.
- `meshcraft-64.png`: embedded native title-bar image, decoded/cached by GPUI.
- `../../packaging/meshcraft.png`: 1024 × 1024 package icon; AppImage, Snap,
  portable archives, macOS ICNS generation and MSIX logo generation use this.
- `../../packaging/windows/meshcraft.ico`: 16, 24, 32, 48, 64, 128 and 256 pixel
  images; Windows executable resource and MSI shortcuts use this.

Regenerate format/size derivatives with `python3 scripts/prepare_app_icon.py`
from the repository root. This requires ImageMagick locally; ordinary builds
use the checked-in images and need no generation service or image converter.
macOS packaging creates ICNS with `sips`/`iconutil` as before. No release matrix
or signing policy changes are needed. Existing tool glyphs remain separate.
