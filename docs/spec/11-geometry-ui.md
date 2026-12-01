# 11 — Geometry generation and UI

Status: **U0–U6 implemented** (2026-11-29). Procedural geometry generated at load time and at run time, textures in the renderer, signed-distance-field (SDF) atlases built with msdfgen from source, and UI as fabric entities drawn by a GPU 2D pass. First consumer: the geowars HUD. §1–§10 are the design as reviewed; §12 records what was built, where it differs and what is measured.

## 1. Principles

- **Geometry is data.** A generated mesh is a fabric mesh asset like an imported one (07 §7): templates name it, the GPU reads it from the mirror. Generators are config (`meshes/*.ron`) plus engine code, not per-project Rust.
- **UI is the game's data.** A UI element is a fabric entity with components (rect, style, text). Slang jobs lay it out, animate it and fill it with game values, exactly like they move ships. Screens are RON, hot-reloadable.
- **Text and icons are SDFs.** Glyphs and vector icons are baked into multi-channel SDF atlases (msdfgen, built from source with FreeType): one texture serves every size, outline and glow come from the same samples.
- **The GPU builds the frame's UI geometry.** The CPU computes one rect per element; a GPU compute pass expands elements into quads (one per panel or icon, one per glyph) from the mirrored UI entities and the atlas metrics, and one instanced draw renders them. No per-frame vertex upload.
- **No new per-frame costs elsewhere.** A static UI uploads nothing (mirror change stamps, 07 §11); a changed score uploads one page.

## 2. Starting point

| Area | Today | Needed |
|---|---|---|
| Procedural meshes | `Mesh::cube/sphere/capsule/plane/convex` in `se-render::mesh`; geowars extrudes its shapes in host Rust | generators in config, named mesh assets, regeneration at run time |
| Mesh asset updates | `store_mesh` at load; `Runtime::update_asset` rewrites a blob but the GPU mirror only sees it at its next full sync | asset blob writes reach the GPU incrementally |
| Textures | asset types `Material.base_color_texture`, `TextureSource` (07 §7.1), no decoding, no GPU images | texture assets, GPU image upload, bindless sampling |
| 2D drawing | none: the scene pass is opaque 3D (mesh shaders, depth, Lambert) | a 2D pass after the scene: instanced quads, premultiplied-alpha blending, clip rects |
| Text | none (geowars shows its score in the window title) | fonts, glyph atlas, layout, drawing |
| UI | none | components, layout, screens, text binding to game values |

## 3. Geometry generation

### 3.1 Load time: `meshes/*.ron`

```ron
Meshes({
    "ship":     Extrude(points: [(0.0, 0.95), (0.7, -0.7), (0.0, -0.3), (-0.7, -0.7)], height: 0.35),
    "wanderer": Extrude(shape: Star(points: 4, outer: 0.95, inner: 0.25, twist: 0.6), height: 0.3),
    "orb":      Sphere(segments: 24, rings: 16, lods: 3),
    "pillar":   Lathe(profile: [(0.0, 0.0), (0.4, 0.0), (0.3, 2.0), (0.0, 2.2)], segments: 24),
    "panel":    RoundedBox(size: (2.0, 0.1, 1.0), radius: 0.08, segments: 4),
    "logo":     Text3D(font: "main", text: "SLANG", size: 1.0, depth: 0.2),
})
```

- Generators: `Box`, `RoundedBox`, `Sphere` (with LODs), `Capsule`, `Plane`, `Extrude` (a polygon or a parametric `Star` / `Polygon(sides)` / `Circle(segments)`), `Lathe` (a profile revolved), `Ribbon` (a polyline swept with a width), `Text3D` (glyph outlines from FreeType, triangulated, extruded). Flat or smooth normals per generator.
- Concave outlines are triangulated (ear clipping with holes, for glyphs); the meshlet builder (07 §7) runs as for imported meshes. Since spec 15 C3 (2026-12-01) every generator, the triangulation and the meshlet builder are the render module's Slang kernels (`render/kernels/mesh.slang`); `se-render` maps `meshes/*.ron` onto kernel calls.
- Every entry becomes a mesh asset named `mesh.<name>`, so templates use `"asset:mesh.ship"` and the host stores no meshes. Geowars' `extrude` and `meshes()` move to `meshes/game.ron`.

### 3.2 Run time

- `se_render::Geometry::regenerate(rt, "ship", generator)` rebuilds a named mesh (size changes allowed); the asset id stays, instances pick it up next frame.
- **Asset writes reach the GPU incrementally.** The runtime records the arena byte ranges of asset blobs written since the last frame (`Runtime::update_asset`, mesh regeneration, atlas updates) and the mirror copies them on its next sync, per copy, instead of waiting for a full sync. This closes the G1 gap (10 §12).
- Generating geometry from Slang jobs (per-entity procedural meshes, e.g. destructible pieces) is not in this plan (UQ6).

## 4. Textures in the renderer

- Render module asset types: `Texture { width, height, format, flags }` (format `RGBA8`, `RGBA8_SRGB`, `R8`) and `TexturePixels` (the pixel blob, one element per texel row block). A texture is a pair of blobs with the same id, like meshes.
- The renderer keeps one GPU image per texture asset, created and uploaded (staging buffer, `vkCmdCopyBufferToImage`) when the texture's blobs change (asset write ranges, §3.2); images live in a **bindless** array of sampled images (`descriptorIndexing`, 07 §2) with one linear-clamp sampler. Shaders index it by texture asset id.
- First users: SDF atlases (§5). Material base-color textures for 3D meshes follow once decoding exists (imported PNG/JPEG decoding is not part of this plan, UQ7).

## 5. SDF atlases (msdfgen + FreeType, from source)

### 5.1 Toolchain

| Script | Builds | Output |
|---|---|---|
| `tools/build-freetype.ps1` | FreeType **2.15.0** (CMake, static, `/MD`; zlib, bzip2, PNG, HarfBuzz and Brotli disabled) | `third_party/freetype-2.15.0` |
| `tools/build-msdfgen.ps1` | msdfgen **1.13.1** with the extensions against that FreeType (`MSDFGEN_USE_VCPKG=OFF`, `MSDFGEN_USE_SKIA=OFF`, `MSDFGEN_DISABLE_SVG=ON`, `MSDFGEN_DISABLE_PNG=ON`, no standalone tool) | `third_party/msdfgen-1.13.1` |

A small C shim (`crates/se-font/shim`), compiled by `build.rs` like `se-import`'s, exposes: open a font from memory, glyph metrics and outline per codepoint, kerning pairs, and "generate an MTSDF of this glyph or shape into this bitmap region".

### 5.2 Atlases

```ron
Fonts({
    "main": (file: "fonts/Main.ttf", charset: [(0x20, 0x7E), (0xA0, 0xFF)], em: 48, range: 4.0),
})
Icons({
    "heart": (path: "M12 21 L4 13 A5 5 0 0 1 12 6 A5 5 0 0 1 20 13 Z", size: 64, range: 4.0),
    "ship":  (path: "M0 -10 L7 7 L0 3 L-7 7 Z", size: 64),
})
```

- **Mode: MTSDF** (RGBA: a multi-channel distance field for sharp corners, plus the true distance in alpha for outlines, glow and shadows).
- `se-font` loads each font, generates every glyph of its charset (and each icon's path, parsed from an SVG path string into msdfgen shape contours by our own parser), and packs them with a shelf packer into one atlas texture per font or icon set (power-of-two size, 2-texel padding).
- Metrics: per glyph `{ codepoint, advance, plane bounds (em units), atlas bounds (texels) }`, kerning pairs, line metrics (ascender, descender, line height), stored as asset blobs (`FontInfo`, `Glyph`, `Kerning`) next to the atlas texture; icons the same with one entry per icon.
- Generated at load time on the worker threads; **cached on disk** (`target/<project>/atlas/<hash>.bin`, keyed by the font bytes, the charset and the parameters), so a second start loads the atlas instead of regenerating it (UQ3).

## 6. UI as fabric entities

### 6.1 Components (the `ui` module, `crates/se-ui/ui`)

| Component | Fields | Written by |
|---|---|---|
| `UiRect` | `anchor_min`, `anchor_max` (F32x2, parent-relative 0..1), `offset_min`, `offset_max` (F32x2, pixels), `pivot` | screens (RON), jobs (animation) |
| `UiNode` | `parent: InstanceRef` (relation `ui_children`, §6.3), `order: U32` (among siblings), `layer: U32`, `visible: U32` | screens, jobs |
| `UiLayout` (mirrored) | `rect: F32x4` (pixels, x0 y0 x1 y1), `clip: F32x4`, `key: U32` (draw order), `alpha: F32` | `ui_layout` (§6.2) |
| `UiStyle` (mirrored) | `color`, `radius`, `border`, `border_color`, `shadow`, `shadow_color` | screens, jobs |
| `UiPanel` (tag) | — a rounded rectangle drawn analytically from the SDF formula (no atlas) | |
| `UiText` (mirrored) | `font: U32`, `size: F32` (pixels), `color`, `align: U32`, `wrap: U32`, `outline: F32`, `outline_color`, `glow: F32` | screens, jobs |
| `UiChars` (mirrored, LookupN of U32) | the text's codepoints | host `set_text`, Slang helpers (§6.4) |
| `UiIcon` (mirrored) | `set: U32` (icon atlas), `icon: U32`, `color` | screens, jobs |
| `UiStack` | `axis: U32`, `spacing: F32`, `item: F32x2` (fixed item size) | screens |

### 6.2 Layout (CPU, Slang)

The `ui_layout` job runs over every UI element and **walks its ancestors** (through `Parent`-style lookups of `UiNode` and `UiRect`, at most 8 levels) to compute its pixel rect from the screen size (a uniform the host sets) and the anchors and offsets on the way; a parent with `UiStack` places a child at `order × (item + spacing)`. It reads `UiRect` and `UiNode`, writes `UiLayout`: no ordering between levels and no same-phase conflict. The cost is O(elements × depth), trivial at UI scale. `key` encodes `(layer, depth-first order)` for drawing back to front. Content-driven sizes (a panel growing with its text) are not in v1 (UQ5).

### 6.3 Hierarchy

The schema declares the relation `ui_children` (child `UiNode.parent`, parent list `UiChildren.items`, despawn policy `Despawn`): despawning a screen removes its widgets (spec 10 §8). Screens attach children with `attach`; jobs can re-parent.

### 6.4 Text from game values

- Host: `ui.set_text(rt, h, "GAME OVER")` writes `UiChars` (host write path, 10 §6.1).
- Slang: generated helpers write list commands: `ui_number(world, h, value, digits)` and `ui_text(world, h, TEXT_<id>)` (static strings from `ui/strings.ron`, interned as constants). A job writes the text only when the value changed (it keeps the last shown value), so a static HUD records nothing.

### 6.5 Screens (`ui/*.ron`)

```ron
Ui({
    "hud": (children: [
        (name: "p1", rect: (anchor: TopLeft, offset: (24.0, 20.0), size: (360.0, 48.0)),
         text: (font: "main", size: 36.0, color: (0.95, 0.95, 1.0, 1.0), outline: 0.15, glow: 0.4)),
        (name: "lives", rect: (anchor: TopRight, offset: (-24.0, 20.0), size: (200.0, 48.0)),
         stack: (axis: Horizontal, spacing: 6.0, item: (40.0, 40.0)), repeat: 3,
         icon: (set: "icons", icon: "heart", color: (1.0, 0.3, 0.45, 1.0))),
        (name: "join", rect: (anchor: Bottom, offset: (0.0, -40.0), size: (600.0, 40.0)),
         panel: (color: (0.0, 0.0, 0.0, 0.5), radius: 12.0), text: (font: "main", size: 28.0, align: Center)),
    ]),
})
```

`se-ui` spawns a screen's entities (templates per widget kind) and attaches them; widgets carry a `UiName` for lookup (`ui.find(rt, "hud.p1")`). Screens reload live like tuning (§8 of spec 10's reload rules: a changed screen is respawned).

## 7. The UI pass (GPU)

1. **Count** (compute, one thread per UI element in the mirror): visible elements report their quad count (panel 1 plus a shadow quad, icon 1, text: its glyph count, from `UiChars` and the font's glyph table).
2. **Scan** (compute, one workgroup): prefix sums in `UiLayout.key` order give every element its first quad; elements were already sorted by key on the CPU side (a sorted id list maintained by `ui_layout`), so the scan is a plain prefix sum (UQ4).
3. **Emit** (compute, one thread per element): writes `UiQuad { rect, uv_rect, color, clip, kind, params }` records. Text layout happens here: glyph advances, kerning, alignment, line wrapping at the element's width, all from the font's metric blobs in the mirror.
4. **Draw**: one indirect instanced draw (vertex path: 4 vertices per instance from the quad record), premultiplied-alpha blending, no depth, scissor from `clip`. The fragment shader evaluates panels analytically (rounded-rect SDF with border and shadow) and glyphs and icons from the MTSDF atlas (median of RGB for the shape, alpha for outline and glow, screen-space range from the derivatives).

The pass runs after the scene and before present, in the same command buffer; offscreen captures include it.

## 8. Where it lives

| Piece | Crate / module |
|---|---|
| Mesh generators, triangulation, `meshes/*.ron` execution, `Geometry::regenerate` | `se-render` (`mesh`, new `geometry`) |
| Asset write ranges for the mirror | `se-exec` (recording), `se-render` (mirror) |
| Texture assets, GPU images, bindless array | `se-render` (render module schema, `renderer`, `gpu`) |
| FreeType + msdfgen shim, glyph and icon SDF generation, atlas packing, metrics, disk cache | `se-font` (new) |
| `meshes/`, `fonts/`, `icons/`, `ui/` config roles | `se-schema` |
| UI module (schema, `ui_layout`, text helpers), screens, `set_text`, `find` | `se-ui` (new) |
| UI pass shaders (count, scan, emit, draw) | `se-render` (`ui.slang`) |

## 9. Milestones

| U | Deliverable | Exit test |
|---|---|---|
| **U0** | FreeType and msdfgen from source (scripts), `se-font` shim and crate: glyph metrics, outlines, kerning, MTSDF per glyph and per SVG path, shelf packer, atlas + metric blobs, disk cache | ASCII atlas of a test font: every glyph present, packing without overlap, MTSDF median at glyph centres inside / outside correct; a second run loads from the cache |
| **U1** | Texture assets, GPU image upload on change, bindless sampled images, asset write ranges reach the mirror | A textured test quad captured offscreen matches its pixels; rewriting a texture shows in the next frame without a full mirror sync |
| **U2** | Mesh generators and `meshes/*.ron`, triangulation with holes, `Text3D`, run-time regeneration | Generated meshes are watertight with outward normals; geowars meshes come from RON, the host stores none; regenerating a mesh shows next frame |
| **U3** | The UI pass: count, scan, emit, draw; panels, glyphs, icons; blending, clip rects | Offscreen captures of reference screens (panel styles, text sizes 12–96 px, outlines, clipping) match within a tolerance |
| **U4** | `se-ui`: components, `ui_layout`, `ui_children`, text helpers, screens from RON, live reload | A nested screen lays out correctly at three window sizes; a score text changes only when the value does (no records otherwise) |
| **U5** | Icons from SVG paths in RON | Icon atlas built; icons drawn at several sizes stay sharp |
| **U6** | Geowars HUD: per-player score and multiplier, lives as icons, best score, join prompt, game-over banner; the window title is plain again | Plays with the HUD; a static HUD uploads nothing per frame; frame cost within 0.2 ms of today |

## 10. Open questions

| Id | Question | Assumption |
|---|---|---|
| UQ1 | Which font ships with the engine (tests and demos)? | An OFL-licensed font (e.g. Noto Sans or Inter) committed under `assets/fonts/` with its license; needs your OK to download |
| UQ2 | MSDF + true SDF (MTSDF) or plain MSDF | MTSDF: one more channel buys outlines and glow without a second atlas |
| UQ3 | Atlas generation cost at start-up | Cached on disk by content hash; regenerated on the workers only when fonts or parameters change |
| UQ4 | Draw order: CPU-sorted element list vs GPU sort | CPU keeps a sorted id list (UI changes rarely); GPU sort only if UIs get large |
| UQ5 | Content-sized layout (auto width from text, flex rows) | Not in v1: anchors, offsets and fixed-size stacks cover the HUD; a measure pass later |
| UQ6 | Geometry generated by Slang jobs (per-entity meshes) | Later; load-time and host-side regeneration first |
| UQ7 | Image decoding for imported textures (PNG, JPEG, KTX2) | Separate step; SDF atlases need none |
| UQ8 | UI input (hover, click, focus, navigation with pads) | Next after U6: hit tests against `UiLayout` from `se-input` cursor and focus moves from `PlayerInput` |
| UQ9 | Complex scripts (shaping, bidi) | Out of scope; FreeType kerning only. HarfBuzz from source if needed |

## 11. Reading the HUD as a game developer

A widget is an entity, so everything a job can do to an entity works on the HUD: a job over `[With("Hud")]` reads game state through scopes (`Players<PlayerState>`, `Global<GameState>`) and writes text with `ui_update_text`, visibility and alpha with `world.set`, only when they change. The layout job and the GPU then do the rest. Screens are data: `ui/hud.ron` names patterns, anchors, styles and the game fields (`values`) of each widget.

## 12. Implemented (U0–U6)

Since spec 12 (W3) `ui_layout` runs as a GPU job writing a GPU-resident `UiLayout` (12 §5, §9); the rows below describe U0–U6 as built.

| U | Result |
|---|---|
| U0 | `tools/build-freetype.ps1` (FreeType 2.15.0) and `tools/build-msdfgen.ps1` (msdfgen 1.13.1 with extensions), both static `/MD` from git tags; `crates/se-font`: C shim (`shim/se_msdf.cpp`, compiled by `tools/build-msdf-shim.ps1`), `Font`, `Shape` (segments, polylines, MTSDF), SVG path parser (M L H V C S Q T A Z), shelf packer, `font_atlas`, `icon_atlas`, disk cache. The engine font is Orbitron (OFL, `assets/fonts/`). An ASCII atlas of Orbitron builds in about 22 ms on the workers (512 x 512) and loads from the cache in about 9 ms. |
| U1 | Asset types `Texture`, `TexturePixels`, `SdfAtlas`, `SdfGlyph`, `SdfKerning` in the render module; `store_texture`, `update_texture`, `store_sdf_atlas`; the renderer keeps one image per texture, bindless at the texture's id (set 1, 256 entries, partially bound) and uploads them again when the texture types' blobs change. Device features added: `runtimeDescriptorArray`, `descriptorBindingPartiallyBound`, `shaderSampledImageArrayNonUniformIndexing`, `shaderDrawParameters`, `shaderDemoteToHelperInvocation`. |
| U2 | `se_render::geometry`: `Box`, `RoundedBox`, `Sphere` (LODs), `Capsule`, `Plane`, `Extrude` (points or `Star` / `Polygon` / `Circle` / `RoundedRect`, holes, flat or smooth sides), `Lathe`, `Ribbon`, `Text3D` (glyph outlines through `OutlineSource`, implemented by `se_ui::Ui`); ear clipping with hole bridging; `build_meshes` names them `mesh.<name>`; `regenerate` replaces a mesh at its id. Geowars' meshes come from `meshes/game.ron`. |
| U3 | `shaders/ui.slang`: gather (the id pages holding `UiLayout`), sort (one workgroup: bitonic sort by draw key, prefix sum of quad counts), emit (one workgroup per element, one thread per character), an indirect instanced draw inside the scene pass; rounded panels with border and shadow, MTSDF glyphs and icons with outline and glow, images; premultiplied alpha. |
| U4 | `crates/se-ui`: the UI module (`se-ui/ui`: components, element patterns, relation `ui_children`, job `ui_layout` in phase `ui`), `Ui` (atlases, prelude, `install`, `set_screen`, `spawn_screen`, `despawn_screen`, `find`, `set_text`, `text`), the `UiString` helpers. |
| U5 | Icon sets in `icons/*.ron` (SVG path data, arcs included), drawn sharp from 16 to 128 pixels. |
| U6 | Geowars HUD (`ui/hud.ron`, jobs `track_score`, `hud_text`, `hud_show`): per-player panels (name or DEMO, score with thousands separators, multiplier), lives as ship icons, best score, a pulsing join prompt, a fading game-over banner with the final score, host-written diagnostics; the window title is plain. |

**Tests** (`se-font/tests/atlas.rs`, `se-render/src/geometry.rs`, `se-render/tests/gpu.rs`, `se-ui/tests/ui.rs`): every ASCII glyph Orbitron has (it has no `^`) in non-overlapping cells, inside/outside correct, cache round trip, variable axis, icons with holes; generated meshes closed and outward, triangulation with holes; a regenerated mesh draws the next frame; a nested screen lays out at 800 x 600, 1024 x 768 and 640 x 360, keys in draw order; a counter's text is written only in the frames it changes (five field sets, none otherwise); offscreen pixels of panels, text, icons and a texture (exact texels), a hidden element not drawn, the element and quad counts; a still UI uploads nothing; a rewritten texture draws the next frame without a full mirror sync; icons sharp at 128 pixels; validation clean.

**Measured** (RTX 4070 Ti, geowars offscreen 1600 x 900, 3600 frames, the same frames compared with and without `--nohud`): the HUD (about 35 elements, 50–120 quads) adds 0.00–0.09 ms of GPU time per frame; simulation time per step is 0.6–0.9 ms either way (within noise). That a still UI uploads nothing is checked by the se-ui test (geowars itself uploads moving instances every frame).

| Deviation from §1–§9 | Why |
|---|---|
| Text is inline in `UiText`: up to 64 Latin-1 characters in `c0..c3` (`U32x4`), not a `UiChars` LookupN list | The generated loaders read it on the GPU as any field, and jobs write it with four `set` records; no list storage in the mirror. Longer text takes several widgets (UQ10) |
| Draw order is sorted on the GPU (one workgroup, up to 2048 visible elements per frame), not from a CPU-sorted id list (UQ4) | No CPU work or upload per frame; the key is computed by `ui_layout` anyway |
| `ui_layout` writes `UiLayout` with `set` records only when it changed, not as an RW component | An RW column is change-stamped whenever its job runs, which would upload every layout page every frame; records stamp only the changed ids. The frame after a change uploads its pages once more (the mirror's second copy) |
| A changed blob of an asset type the GPU reads (`Runtime::update_asset`, mesh regeneration) syncs the mirror fully, not by byte ranges (§3.2) | Such writes are rare; ranges per copy would need write logs in the fabric. Textures are images and do not touch the mirror |
| `Texture.pixels` names its `TexturePixels` blob (not "the same id") | Like `Mesh` names its blobs: ids stay consistent whatever else is stored |
| Icon sets (`Icons({"set": (view, em, range, icons: {...})})`), static strings in `ui/*.ron` (`strings:`), not per-icon entries and `ui/strings.ron` | One atlas per set; one file role for screens and their strings |
| Text from jobs: `UiString`, `ui_push*`, `ui_update_text` instead of `ui_number` / `ui_text` | Build any text, then one comparison and at most five records |
| Draw key: `layer << 56`, then sibling order + 1 per level, root first (seven levels, orders below 255) | Depth-first order without a traversal: parents before children, siblings in order |
| Every element pattern has `UiStack` (axis 0: no stacking) and `UiChildren` | A parent's stack is found through one lookup, whatever the parent's pattern |
| Engine additions: `Runtime::attach` (host-side relation link), `FrameStats::sets`, `WorldCommands.set` for `uint2` and `uint4` | Screens are built between frames; tests count field sets; text words are `uint4` |

| Open | Status |
|---|---|
| UQ1 font | Resolved: Orbitron (OFL 1.1) in `assets/fonts/` with its license |
| UQ2 MTSDF | Resolved: MTSDF |
| UQ3 start-up cost | Resolved: cache by content hash (`target/<project>/atlas/`) |
| UQ4 sort | Resolved: GPU sort |
| UQ5, UQ6, UQ7, UQ8, UQ9 | Open as above. Kerning comes from the font's `kern` table only; Orbitron has none (its kerning is in GPOS) |
| UQ10 | Long text: more than 64 characters per widget (a LookupN text component the GPU walks), Unicode beyond Latin-1 |
| UQ11 | Visible UI elements above 2048 per frame are dropped by the sort (counted in `GpuStats::ui_elements`); textures above 256 are not sampled |
