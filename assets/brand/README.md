# BornCut brand assets

The BornCut brand kit: a monochrome silver/graphite mark and `BornCut` wordmark. Vector sources
are the masters; PNGs and the ICO are rendered from them. All artwork is original vector
geometry (no fonts, no raster embeds, no third-party marks).

## Files

| File | Format | Use |
| --- | --- | --- |
| `borncut-icon.svg` | 204x204 viewBox, vector | Icon master (three layers, gradients, rims) |
| `borncut-icon.png` | 1024x1024 RGBA, transparent | Large icon, store/readme art |
| `borncut-logo.svg` | 490x151 viewBox, vector | Horizontal lockup for dark backgrounds (transparent) |
| `borncut-logo.png` | 980x302 RGBA, transparent (2x of the SVG) | Dark-background lockup raster |
| `borncut-light.svg` | 490x151 viewBox, vector | Horizontal lockup for light backgrounds (transparent) |
| `borncut-light.png` | 980x302 RGBA, transparent (2x of the SVG) | Light-background lockup raster |
| `borncut.ico` | Multi-resolution ICO, 32-bit RGBA | App / window / installer icon (see below) |
| `borncut-preview.png` | 1440x1312 RGBA | Preview board: both lockups, actual-size strips, magnified small sizes |

## Mark

The mark is an **upright three-tier triangle** in the spirit of the BornCompress icon: the apex
points up, the base is broad and horizontal at the bottom, and two slanted cuts divide the mark
into stacked tiers.

- Overall shape: an upright rounded triangle in the 16-unit mark frame, apex at `(8.00, 1.35)`
  and base from `(1.35, 14.10)` to `(14.65, 14.10)`. Two parallel cuts
  (`-sin 8deg * x + cos 8deg * y` at levels `c1 = 4.95` and `c2 = 8.55`) split it into three
  separated layers: a top **apex triangle**, a **middle trapezoid** and a **bottom base
  trapezoid**.
- The cuts are **true transparent gaps** (1.05 local units wide) that slope slightly down to
  the right (8 degrees). The background shows through each gap; no white or background-coloured
  strokes are drawn over the shapes.
- Corners are subtly rounded (radius 0.9, `stroke-linejoin="round"`), and every tier has a slim
  contrasting rim (stroke width 0.44 local units) - light rims on the graphite tiers, a graphite
  rim on the silver apex - so all three tiers read on dark and light backgrounds.
- Fills are diagonal gradients within the neutral palette: apex silver `#E9E9E9` -> `#CFCFCF`,
  middle graphite `#737373` -> `#404040`, base `#404040` -> `#0A0A0A`. Ink is centred in the
  204x204 canvas and fills about 86% of its width and 83% of its height.
- Original BornCut geometry built from the BornCompress layer language; it is not the CapCut
  mark or any other third-party logo.

## Wordmark and lockups

- `Born` (`B`, `o`, `r`, `n`) and the `C` are the original vector outlines from the BornCompress
  logo, reused verbatim. `ompress` is dropped.
- `u` is the original `n` outline flipped vertically (same stroke weight, x-height, baseline,
  round terminals). `t` is a custom round-capped vector stroke (5.15 units, matching the
  reference stems) with a stem, crossbar and curved foot.
- Casing is exactly `BornCut`. Lockups keep the BornCompress logo layout: mark at
  `translate(35.8806 1.2836) scale(9.70149)` and wordmark at `translate(71.97 -270.21)`, with
  16.5 units of right margin (490x151 viewBox).
- Two-tone fills:
  - Dark (`borncut-logo.*`): `Born` silver `#E9E9E9`; `Cut` gradient `#CFCFCF` -> `#737373`.
  - Light (`borncut-light.*`): `Born` near-black `#181818`; `Cut` gradient `#737373` -> `#404040`.

## Palette

Strictly neutral monochrome: every solid fill, gradient stop and rim has R = G = B. The values
are the luminance-equivalent neutral grays of the cool-tinted brief hexes, so the rendered PNGs
stay exactly neutral (max channel difference 0) while keeping the same lightness.

| Token | Hex | Neutral equivalent of | Use |
| --- | --- | --- | --- |
| Silver hi | `#E9E9E9` | `#E6E9ED` | Apex gradient start, middle rim, dark `Born` |
| Silver lo | `#CFCFCF` | `#C9CED5` | Apex gradient end, base rim, dark `Cut` start |
| Graphite hi | `#737373` | `#6C727B` | Middle gradient start, apex rim, dark `Cut` end, light `Cut` start |
| Graphite lo | `#404040` | `#3B3F46` | Middle gradient end, base gradient start, light `Cut` end |
| Near-black hi | `#181818` | `#16181B` | Base gradient end, light `Born` |
| Near-black lo | `#0A0A0A` | `#090A0C` | Base gradient end, palette floor |

No tile, square or background shape is part of the icon; all PNGs and SVGs have transparent
backgrounds (the preview board is the only opaque image).

## borncut.ico

- Nine sizes in one file: **16, 20, 24, 32, 40, 48, 64, 128, 256 px**; 32-bit RGBA, PNG-compressed
  entries (256 px is PNG as Windows requires).
- Every frame is rendered **individually from SVG at its exact pixel size** (resvg) - no frame is
  a downscale of another. Frames are pixel-identical to rendering the SVG at that size.
- **Size-appropriate detail:** 16, 20, 24 and 32 px use a compact upright variant of the mark
  (flat palette fills, wider 1.5-unit gaps, thinner rims, slightly smaller ink at scale 12.8 so
  a 1 px transparent border stays clean at 16 px) so the apex triangle, middle trapezoid and
  base trapezoid stay readable on dark and light taskbars. 40 px and up use the full gradient
  master.
- Frames are in ascending size order and pixel-distinct; the file is about 18 KB.
- Embedded into `BornCut.exe` by `native/crates/gui/build.rs` (`1 ICON "assets\brand\borncut.ico"`
  plus `VERSIONINFO`, compiled with `rc.exe`), staged by `native/package.ps1`, and used as the
  WiX installer icon by `installer/build-msi.ps1`.

## Preview board

`borncut-preview.png` shows the dark and light lockups, the actual-pixel ICO frames from 16 to
64 px on dark and light strips, and nearest-neighbor magnified crops of the 16, 24 and 32 px
frames (12x, 8x and 6x) on both backgrounds.

## Regenerating and verifying

- SVG sources: edit by hand or regenerate with any SVG renderer. PNGs: render the SVG at the
  target size with a transparent background (`borncut-icon.png` at 1024, lockups at 2x = 980x302).
- ICO: render each size from `borncut-icon.svg` (40 px and up) or the compact variant (16-32 px)
  at the exact pixel size and pack as 32-bit PNG entries.
- Checks used for this kit:
  - `borncut-icon.png` is 1024x1024 RGBA; lockup PNGs are 980x302 RGBA; corner alpha is 0 on
    all three.
  - Every colour attribute in the three SVGs parses as `#RRGGBB` with R = G = B; rendered pixels
    have max |R-G| = max |G-B| = 0.
  - SVGs contain no `<text>`, `<image>`, `<script>` or external references and have unique ids.
  - `borncut.ico` reports all nine sizes and decodes to nine distinct 32-bit RGBA frames, each
    matching a direct SVG render at that size.
  - Orientation: the top opaque rows of `borncut-icon.png` are narrow and centred near x = 512,
    the bottom rows span about 85% of the width, the alpha mask has exactly three disconnected
    tiers widening downward, the gap centre lines sample alpha 0 across the triangle, and both
    gaps slope down to the right. The lockups show the same upright mark; every ICO frame is
    narrow at the top and broad at the base with three tiers.
  - `BornCut.exe` carries the same icon resources (RT_ICON / RT_GROUP_ICON) after a rebuild.
