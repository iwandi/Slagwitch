//! Packed MTSDF atlases (spec 11 §5.2): glyph cells sized from each shape's bounds plus the
//! distance range, a shelf packer, generation on the worker threads, RGBA8 pixels (row 0 at the
//! top) and the metrics layout needs. Cached on disk by a hash of the inputs.
use crate::{Font, Shape, parse_svg_path};
use std::path::Path;

/// Line metrics of a font, in em.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    pub ascender: f32,
    pub descender: f32,
    pub line_height: f32,
    pub underline_y: f32,
    pub underline_thickness: f32,
}

/// One glyph (or icon) of an atlas.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AtlasGlyph {
    /// Codepoint (fonts) or index in the set (icons).
    pub key: u32,
    /// Advance in em (icons: 1).
    pub advance: f32,
    /// The quad of the cell relative to the pen (left, bottom, right, top in em, y up); zero for
    /// empty glyphs (a space).
    pub plane: [f32; 4],
    /// The cell in the atlas (x0, y0, x1, y1 in texels, y down).
    pub uv: [f32; 4],
}

/// A packed atlas.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Atlas {
    pub width: u32,
    pub height: u32,
    /// RGBA8: the multi-channel distance in RGB (median = the shape), the true distance in A;
    /// 128 on the outline, above inside.
    pub pixels: Vec<u8>,
    /// Sorted by key.
    pub glyphs: Vec<AtlasGlyph>,
    /// (first, second, adjustment in em), sorted.
    pub kerning: Vec<(u32, u32, f32)>,
    pub metrics: Metrics,
    /// Texels per em.
    pub em: f32,
    /// Distance range in texels (the field spans +-range/2 around the outline).
    pub range: f32,
}

impl Atlas {
    pub fn glyph(&self, key: u32) -> Option<&AtlasGlyph> {
        self.glyphs.binary_search_by_key(&key, |g| g.key).ok().map(|i| &self.glyphs[i])
    }
}

/// A vector icon: SVG path data in a `view` x `view` box (y down, like SVG).
#[derive(Clone, Debug, PartialEq)]
pub struct IconSpec {
    pub name: String,
    pub path: String,
    pub view: f32,
}

const CACHE_VERSION: u32 = 1;
/// Texels between cells (linear filtering never reads a neighbor).
const GAP: u32 = 1;

/// Packs rectangles (`w`, `h`) into a power-of-two atlas with shelves, tallest first. Returns the
/// atlas size and each rectangle's position (in input order).
pub fn pack(sizes: &[(u32, u32)]) -> ((u32, u32), Vec<(u32, u32)>) {
    let mut order: Vec<usize> = (0..sizes.len()).filter(|&i| sizes[i].0 > 0 && sizes[i].1 > 0).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(sizes[i].1), std::cmp::Reverse(sizes[i].0), i));
    let area: u64 = order.iter().map(|&i| (sizes[i].0 + GAP) as u64 * (sizes[i].1 + GAP) as u64).sum();
    let widest = order.iter().map(|&i| sizes[i].0 + GAP).max().unwrap_or(1);
    let mut w = ((area as f64).sqrt() as u32).max(widest).max(16).next_power_of_two();
    loop {
        let mut pos = vec![(0u32, 0u32); sizes.len()];
        let (mut x, mut y, mut shelf) = (0u32, 0u32, 0u32);
        for &i in &order {
            let (cw, ch) = (sizes[i].0 + GAP, sizes[i].1 + GAP);
            if x + cw > w {
                y += shelf;
                x = 0;
                shelf = 0;
            }
            pos[i] = (x, y);
            x += cw;
            shelf = shelf.max(ch);
        }
        let h = (y + shelf).max(1).next_power_of_two();
        if h <= w {
            return ((w, h), pos);
        }
        w *= 2;
    }
}

struct Cell {
    key: u32,
    advance: f32,
    shape: Option<Shape>,
    size: (u32, u32),
    plane: [f32; 4],
    translate: [f64; 2],
}

/// The cell of a shape at `em` texels per em with distance range `range` texels.
fn cell(key: u32, advance: f32, shape: Option<Shape>, em: f32, range: f32) -> Cell {
    let pad = (range * 0.5).ceil() + 1.0;
    let Some(b) = shape.as_ref().and_then(|s| s.bounds()) else {
        return Cell { key, advance, shape: None, size: (0, 0), plane: [0.0; 4], translate: [0.0; 2] };
    };
    let w = ((b[2] - b[0]) * em + 2.0 * pad).ceil() as u32;
    let h = ((b[3] - b[1]) * em + 2.0 * pad).ceil() as u32;
    // the cell's lower left corner in shape units; pixel = em * (shape + translate)
    let (l, bt) = (b[0] - pad / em, b[1] - pad / em);
    Cell { key, advance, shape, size: (w, h), plane: [l, bt, l + w as f32 / em, bt + h as f32 / em], translate: [-l as f64, -bt as f64] }
}

fn build(mut cells: Vec<Cell>, em: f32, range: f32, metrics: Metrics, kerning: Vec<(u32, u32, f32)>) -> Atlas {
    cells.sort_by_key(|c| c.key);
    let sizes: Vec<(u32, u32)> = cells.iter().map(|c| c.size).collect();
    let ((w, h), pos) = pack(&sizes);
    // one float field per cell, generated in parallel, then quantized into the atlas
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).clamp(1, 16);
    let fields: Vec<Vec<f32>> = std::thread::scope(|s| {
        let chunk = cells.len().div_ceil(threads).max(1);
        let handles: Vec<_> = cells
            .chunks(chunk)
            .map(|part| {
                s.spawn(move || {
                    part.iter()
                        .map(|c| {
                            let Some(shape) = &c.shape else { return Vec::new() };
                            let (cw, ch) = c.size;
                            let mut px = vec![0f32; (cw * ch * 4) as usize];
                            shape.mtsdf(&mut px, [cw, ch], 4 * cw as usize, em as f64, c.translate, (range / em) as f64);
                            px
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().expect("mtsdf worker")).collect()
    });
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut glyphs = Vec::with_capacity(cells.len());
    for (i, c) in cells.iter().enumerate() {
        let (cw, ch) = c.size;
        let (x0, y0) = pos[i];
        for y in 0..ch {
            for x in 0..cw * 4 {
                let v = fields[i][(y * cw * 4 + x) as usize];
                pixels[((y0 + y) * w * 4 + x0 * 4 + x) as usize] = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
        let uv = if cw > 0 { [x0 as f32, y0 as f32, (x0 + cw) as f32, (y0 + ch) as f32] } else { [0.0; 4] };
        glyphs.push(AtlasGlyph { key: c.key, advance: c.advance, plane: c.plane, uv });
    }
    Atlas { width: w, height: h, pixels, glyphs, kerning, metrics, em, range }
}

/// FNV-1a over the inputs of an atlas.
struct Hash(u64);
impl Hash {
    fn new() -> Hash {
        Hash(0xcbf29ce484222325 ^ CACHE_VERSION as u64)
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Hash {
        for &x in b {
            self.0 = (self.0 ^ x as u64).wrapping_mul(0x100000001b3);
        }
        self.bytes_len(b.len())
    }
    fn bytes_len(&mut self, n: usize) -> &mut Hash {
        for x in (n as u64).to_le_bytes() {
            self.0 = (self.0 ^ x as u64).wrapping_mul(0x100000001b3);
        }
        self
    }
    fn f32(&mut self, v: f32) -> &mut Hash {
        self.bytes(&v.to_le_bytes())
    }
}

fn cached(cache: Option<&Path>, key: u64, make: impl FnOnce() -> Result<Atlas, String>) -> Result<Atlas, String> {
    let file = cache.map(|d| d.join(format!("{key:016x}.atlas")));
    if let Some(a) = file.as_ref().and_then(|f| std::fs::read(f).ok()).and_then(|b| decode(&b)) {
        return Ok(a);
    }
    let a = make()?;
    if let Some(f) = &file {
        // a cache that cannot be written only costs time
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let tmp = f.with_extension("tmp");
        if std::fs::write(&tmp, encode(&a)).is_ok() {
            let _ = std::fs::rename(&tmp, f);
        }
    }
    Ok(a)
}

/// An atlas of a font's glyphs for the codepoint ranges `charset` (inclusive), `em` texels per em,
/// distance range `range` texels; `axes` set variation axes of a variable font. With `cache`,
/// a previous result for the same inputs is loaded from that directory instead.
pub fn font_atlas(
    font: &[u8],
    charset: &[(u32, u32)],
    em: f32,
    range: f32,
    axes: &[(String, f64)],
    cache: Option<&Path>,
) -> Result<Atlas, String> {
    let mut h = Hash::new();
    h.bytes(b"font").bytes(font).f32(em).f32(range);
    for &(a, b) in charset {
        h.bytes(&a.to_le_bytes()).bytes(&b.to_le_bytes());
    }
    for (t, v) in axes {
        h.bytes(t.as_bytes()).bytes(&v.to_le_bytes());
    }
    cached(cache, h.0, || {
        let mut f = Font::open(font)?;
        for (t, v) in axes {
            f.set_axis(t, *v)?;
        }
        let mut cps: Vec<u32> = charset.iter().flat_map(|&(a, b)| a..=b).collect();
        cps.sort_unstable();
        cps.dedup();
        let mut cells = Vec::new();
        let mut have = Vec::new();
        for cp in cps {
            if let Some((shape, adv)) = f.glyph(cp) {
                cells.push(cell(cp, adv, Some(shape), em, range));
                have.push(cp);
            }
        }
        let mut kerning = Vec::new();
        for &a in &have {
            for &b in &have {
                let k = f.kerning(a, b);
                if k != 0.0 {
                    kerning.push((a, b, k));
                }
            }
        }
        Ok(build(cells, em, range, f.metrics(), kerning))
    })
}

/// An atlas of vector icons (keys = their index in `icons`), `em` texels per icon box.
pub fn icon_atlas(icons: &[IconSpec], em: f32, range: f32, cache: Option<&Path>) -> Result<Atlas, String> {
    let mut h = Hash::new();
    h.bytes(b"icons").f32(em).f32(range);
    for i in icons {
        h.bytes(i.path.as_bytes()).f32(i.view);
    }
    cached(cache, h.0, || {
        let mut cells = Vec::new();
        for (k, i) in icons.iter().enumerate() {
            let segs = parse_svg_path(&i.path, i.view).map_err(|e| format!("icon \"{}\": {e}", i.name))?;
            // the box spans 0..1 em
            let unit: Vec<_> = segs
                .iter()
                .map(|s| {
                    let n = |p: [f32; 2]| [p[0] / i.view, p[1] / i.view];
                    match *s {
                        crate::Segment::Contour => crate::Segment::Contour,
                        crate::Segment::Line(a, b) => crate::Segment::Line(n(a), n(b)),
                        crate::Segment::Quad(a, b, c) => crate::Segment::Quad(n(a), n(b), n(c)),
                        crate::Segment::Cubic(a, b, c, d) => crate::Segment::Cubic(n(a), n(b), n(c), n(d)),
                    }
                })
                .collect();
            cells.push(cell(k as u32, 1.0, Some(Shape::new(&unit)), em, range));
        }
        let m = Metrics { ascender: 1.0, descender: 0.0, line_height: 1.0, ..Default::default() };
        Ok(build(cells, em, range, m, Vec::new()))
    })
}

// ---- cache files -------------------------------------------------------------------------------
fn encode(a: &Atlas) -> Vec<u8> {
    let mut b = Vec::with_capacity(a.pixels.len() + a.glyphs.len() * 40 + 64);
    let u = |v: u32, b: &mut Vec<u8>| b.extend_from_slice(&v.to_le_bytes());
    b.extend_from_slice(b"SEAT");
    for v in [CACHE_VERSION, a.width, a.height, a.glyphs.len() as u32, a.kerning.len() as u32] {
        u(v, &mut b);
    }
    let m = a.metrics;
    for v in [a.em, a.range, m.ascender, m.descender, m.line_height, m.underline_y, m.underline_thickness] {
        u(v.to_bits(), &mut b);
    }
    for g in &a.glyphs {
        u(g.key, &mut b);
        u(g.advance.to_bits(), &mut b);
        for v in g.plane.iter().chain(&g.uv) {
            u(v.to_bits(), &mut b);
        }
    }
    for &(x, y, k) in &a.kerning {
        u(x, &mut b);
        u(y, &mut b);
        u(k.to_bits(), &mut b);
    }
    b.extend_from_slice(&a.pixels);
    b
}

fn decode(b: &[u8]) -> Option<Atlas> {
    let mut i = 4;
    let mut u = || {
        let v = u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?);
        i += 4;
        Some(v)
    };
    if b.get(..4)? != b"SEAT" || u()? != CACHE_VERSION {
        return None;
    }
    let (width, height, glyphs, kerns) = (u()?, u()?, u()? as usize, u()? as usize);
    let mut f = [0f32; 7];
    for v in &mut f {
        *v = f32::from_bits(u()?);
    }
    let mut a = Atlas {
        width,
        height,
        em: f[0],
        range: f[1],
        metrics: Metrics { ascender: f[2], descender: f[3], line_height: f[4], underline_y: f[5], underline_thickness: f[6] },
        ..Default::default()
    };
    for _ in 0..glyphs {
        let (key, advance) = (u()?, f32::from_bits(u()?));
        let mut v = [0f32; 8];
        for x in &mut v {
            *x = f32::from_bits(u()?);
        }
        a.glyphs.push(AtlasGlyph { key, advance, plane: [v[0], v[1], v[2], v[3]], uv: [v[4], v[5], v[6], v[7]] });
    }
    for _ in 0..kerns {
        a.kerning.push((u()?, u()?, f32::from_bits(u()?)));
    }
    let n = (width * height * 4) as usize;
    a.pixels = b.get(i..i + n)?.to_vec();
    (i + n == b.len()).then_some(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_without_overlap() {
        let sizes: Vec<(u32, u32)> = (0..200).map(|i| (5 + (i * 7) % 40, 8 + (i * 13) % 30)).collect();
        let ((w, h), pos) = pack(&sizes);
        assert!(w.is_power_of_two() && h.is_power_of_two() && h <= w);
        for i in 0..sizes.len() {
            let (a, s) = (pos[i], sizes[i]);
            assert!(a.0 + s.0 <= w && a.1 + s.1 <= h);
            for j in 0..i {
                let (b, t) = (pos[j], sizes[j]);
                let apart = a.0 + s.0 + GAP <= b.0 || b.0 + t.0 + GAP <= a.0 || a.1 + s.1 + GAP <= b.1 || b.1 + t.1 + GAP <= a.1;
                assert!(apart, "cells {i} and {j} overlap");
            }
        }
    }
}
