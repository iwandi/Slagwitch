# Spike R0: Vulkan bring-up with Slang → SPIR-V and shader hot reload

**Result: ✅ pass** · 2026-11-28 · AMD Radeon RX 9070 XT (Vulkan 1.4.315 device, AMD driver) · `ash` 0.38.0 (Vulkan 1.3.281 headers) · Slang 2026.8 built from source · Windows 11

Pass criterion (07-rendering §9): triangle on screen, validation clean, shader edit visible without restart.

## Run

```powershell
cargo run --release                                         # interactive: edit shaders/triangle.slang while it runs
cargo run --release -- --frames 300 --capture target\f.png  # auto-exit and write the last frame as PNG
cargo run --release -- --present mailbox                    # fifo (default) | mailbox | immediate
```

Requires `VULKAN_SDK` (for `vulkan-1.lib` and validation layers) and the self-built slangc in `third_party/slang-src-2026.8` (`tools/build-slang.ps1`).

## What it does

| Part | Implementation |
|---|---|
| Window | Raw Win32 (`src/win32.rs`, ~150 lines, hand-declared user32/kernel32). No windowing crate |
| Vulkan | `ash` with `linked` (links `vulkan-1.lib`, no other crates). API 1.3 instance; the device runs 1.4 |
| Device features | Reports and enables the required set from 07 §2 (BDA, scalar layout, descriptor indexing, timeline semaphores, indirect count, 8/16-bit storage, draw parameters, dynamic rendering, sync2, maintenance4, int64) |
| Presentation | Swapchain `B8G8R8A8_SRGB`, FIFO, 3 images, recreated on resize or `OUT_OF_DATE`. One render-done semaphore per swapchain image |
| Rendering | Dynamic rendering, `synchronization2` barriers, `vkQueueSubmit2`, 2 frames in flight |
| Shaders | `slangc -target spirv -profile spirv_1_6 -fvk-use-entrypoint-name -fvk-use-scalar-layout`: one SPIR-V module, entries `vsMain` and `psMain`, passes `spirv-val` for Vulkan 1.3 |
| Hot reload | Polls the shader file's mtime every 200 ms, recompiles, builds the new pipeline, swaps it at the frame boundary. A failed compile keeps the old pipeline and prints the Slang diagnostic |
| Capture | `--capture` copies the last swapchain image into a host buffer and writes a PNG (`src/png.rs`, dependency-free) |

## Results

```
device: AMD Radeon RX 9070 XT (Vulkan 1.4.315)
features (07-rendering §2): all 14 required present; optional meshShader, sparseBinding,
                            sparseResidencyBuffer also present
swapchain: 1280x720 B8G8R8A8_SRGB FIFO, 3 images
shader: 641 SPIR-V words, compiled in ~190 ms
~120 fps (FIFO = display refresh)
frames: 300, validation: 0 errors, 0 warnings
```

Hot-reload test with the app running (1500 frames):

1. The fragment shader was changed to `1.0 - i.color`. Log: `[reload] shader recompiled and pipeline swapped in 210 ms`, and the captured frame shows inverted colors.
2. A syntax error was introduced. Log: `[reload] failed, keeping previous pipeline` followed by the Slang `E20002` diagnostic with file, line and column. Rendering continued.
3. The error was fixed: reloaded in 189 ms.
4. The run ended with `reloads: 2, validation: 0 errors, 0 warnings`.

## Findings

1. **The self-built Slang emits valid Vulkan SPIR-V directly** (no DXC, no glslang). Both stages are in one module, and with `-fvk-use-entrypoint-name` the entries keep their Slang names.
2. **`ash` 0.38 has Vulkan 1.3.281 headers**, so Vulkan 1.4 core structs are not available by name. Everything 07 §2 needs is core in 1.3, or an extension (mesh shaders). The spec's wording becomes "Vulkan 1.3 API on a 1.4 device".
3. **Raw Win32 is enough** (Q14). The window, message pump and resize handling take ~150 lines, and no windowing crate is needed.
4. **Reload cost is about 190–210 ms**, almost all of it slangc process start and compile. The pipeline build is negligible. The JIT/API path (spike S3) can drop the process spawn later.
5. The spike swaps pipelines with `vkDeviceWaitIdle`. The engine will retire old pipelines after their last frame's fence instead (no stall).
6. A `WM_SIZE` message arrives when the window first shows. Swapchain recreation is skipped when the size didn't change.
7. Background clear `(0.02, 0.02, 0.03)` appears as `#27272F`: the linear → sRGB conversion of the `_SRGB` swapchain works as expected.
