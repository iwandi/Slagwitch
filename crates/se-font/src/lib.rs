//! Slang-Eng SDF atlases (spec 11 §5): glyphs of fonts and vector icons (SVG path data) become
//! multi-channel + true signed distance fields (MTSDF) through msdfgen and FreeType, both built
//! from source (`tools/build-freetype.ps1`, `tools/build-msdfgen.ps1`), packed into one RGBA8
//! atlas per font or icon set with the metrics text layout needs. Atlases are cached on disk by a
//! hash of their inputs. Load-time work: allocates.
mod atlas;
mod path;

pub use atlas::{Atlas, AtlasGlyph, IconSpec, Metrics, font_atlas, icon_atlas, pack};
pub use path::parse_svg_path;
use std::ffi::{CString, c_void};

/// Directory of the fonts that ship with the engine (`assets/fonts`).
pub fn engine_fonts() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("SE_FONT_ASSETS"))
}

#[allow(non_camel_case_types)]
type SeFont = c_void;
#[allow(non_camel_case_types)]
type SeShape = c_void;

unsafe extern "C" {
    fn se_font_open(data: *const u8, len: i32) -> *mut SeFont;
    fn se_font_close(f: *mut SeFont);
    fn se_font_axis(f: *mut SeFont, tag: *const i8, value: f64) -> i32;
    fn se_font_metrics(f: *mut SeFont, out: *mut f64) -> i32;
    fn se_font_glyph(f: *mut SeFont, cp: u32, advance: *mut f64) -> *mut SeShape;
    fn se_font_kerning(f: *mut SeFont, a: u32, b: u32, k: *mut f64) -> i32;
    fn se_shape_build(rec: *const f32, n: i32) -> *mut SeShape;
    fn se_shape_free(s: *mut SeShape);
    fn se_shape_bounds(s: *const SeShape, out: *mut f64) -> i32;
    fn se_shape_segments(s: *const SeShape, out: *mut f32, cap: i32) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn se_shape_mtsdf(s: *const SeShape, out: *mut f32, w: i32, h: i32, stride: i32, sx: f64, sy: f64, tx: f64, ty: f64, range: f64);
}

/// A font file opened through FreeType (TrueType, OpenType, CFF; variable fonts at their default
/// instance unless an axis is set). Coordinates are in em units, y up, the baseline at 0.
pub struct Font {
    raw: *mut SeFont,
    // FreeType reads the file's bytes while the face lives
    _data: Vec<u8>,
}

impl Font {
    pub fn open(bytes: &[u8]) -> Result<Font, String> {
        let data = bytes.to_vec();
        let raw = unsafe { se_font_open(data.as_ptr(), data.len() as i32) };
        if raw.is_null() {
            return Err("FreeType cannot read the font".into());
        }
        Ok(Font { raw, _data: data })
    }

    /// Sets a variation axis of a variable font (`"wght"`, `"wdth"`, ...).
    pub fn set_axis(&mut self, tag: &str, value: f64) -> Result<(), String> {
        let t = CString::new(tag).map_err(|e| e.to_string())?;
        if unsafe { se_font_axis(self.raw, t.as_ptr(), value) } == 0 {
            return Err(format!("the font has no variation axis \"{tag}\""));
        }
        Ok(())
    }

    pub fn metrics(&self) -> Metrics {
        let mut m = [0f64; 5];
        unsafe { se_font_metrics(self.raw, m.as_mut_ptr()) };
        Metrics {
            ascender: m[0] as f32,
            descender: m[1] as f32,
            line_height: m[2] as f32,
            underline_y: m[3] as f32,
            underline_thickness: m[4] as f32,
        }
    }

    /// The outline of codepoint `cp` and its advance; `None` if the font has no glyph for it.
    pub fn glyph(&self, cp: u32) -> Option<(Shape, f32)> {
        let mut adv = 0f64;
        let s = unsafe { se_font_glyph(self.raw, cp, &mut adv) };
        (!s.is_null()).then(|| (Shape { raw: s }, adv as f32))
    }

    /// Kerning between `a` and `b` (added to `a`'s advance), from the font's `kern` table.
    pub fn kerning(&self, a: u32, b: u32) -> f32 {
        let mut k = 0f64;
        if unsafe { se_font_kerning(self.raw, a, b, &mut k) } == 0 { 0.0 } else { k as f32 }
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe { se_font_close(self.raw) };
    }
}

/// One segment of a shape outline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    /// Starts a new closed contour.
    Contour,
    Line([f32; 2], [f32; 2]),
    Quad([f32; 2], [f32; 2], [f32; 2]),
    Cubic([f32; 2], [f32; 2], [f32; 2], [f32; 2]),
}

/// A vector shape (closed contours of lines and Bézier curves), normalized and edge-colored for
/// MTSDF generation. Read-only once built: generation may run on several threads.
pub struct Shape {
    raw: *mut SeShape,
}

// the shim never mutates a shape after building it
unsafe impl Send for Shape {}
unsafe impl Sync for Shape {}

impl Shape {
    /// Builds a shape from segments (each contour starts with `Segment::Contour`).
    pub fn new(segments: &[Segment]) -> Shape {
        let rec: Vec<f32> = segments
            .iter()
            .flat_map(|s| match *s {
                Segment::Contour => [0.0; 9],
                Segment::Line(a, b) => [1.0, a[0], a[1], b[0], b[1], 0.0, 0.0, 0.0, 0.0],
                Segment::Quad(a, b, c) => [2.0, a[0], a[1], b[0], b[1], c[0], c[1], 0.0, 0.0],
                Segment::Cubic(a, b, c, d) => [3.0, a[0], a[1], b[0], b[1], c[0], c[1], d[0], d[1]],
            })
            .collect();
        Shape { raw: unsafe { se_shape_build(rec.as_ptr(), segments.len() as i32) } }
    }

    /// Left, bottom, right, top; `None` for an empty shape (a space).
    pub fn bounds(&self) -> Option<[f32; 4]> {
        let mut b = [0f64; 4];
        (unsafe { se_shape_bounds(self.raw, b.as_mut_ptr()) } != 0).then(|| b.map(|v| v as f32))
    }

    /// The outline as segments (after normalization: the outside is to the right of the contours).
    pub fn segments(&self) -> Vec<Segment> {
        let n = unsafe { se_shape_segments(self.raw, std::ptr::null_mut(), 0) } as usize;
        let mut rec = vec![0f32; 9 * n];
        unsafe { se_shape_segments(self.raw, rec.as_mut_ptr(), n as i32) };
        rec.as_chunks::<9>()
            .0
            .iter()
            .map(|r| {
                let p = |k: usize| [r[1 + 2 * k], r[2 + 2 * k]];
                match r[0] as u32 {
                    1 => Segment::Line(p(0), p(1)),
                    2 => Segment::Quad(p(0), p(1), p(2)),
                    3 => Segment::Cubic(p(0), p(1), p(2), p(3)),
                    _ => Segment::Contour,
                }
            })
            .collect()
    }

    /// Closed polylines of the outline, curves flattened to within `tolerance` (shape units).
    pub fn polylines(&self, tolerance: f32) -> Vec<Vec<[f32; 2]>> {
        let mut out: Vec<Vec<[f32; 2]>> = Vec::new();
        let lerp = |a: [f32; 2], b: [f32; 2], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let dist = |a: [f32; 2], b: [f32; 2]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
        for s in self.segments() {
            if s == Segment::Contour {
                out.push(Vec::new());
                continue;
            }
            let Some(poly) = out.last_mut() else { continue };
            // the start point of each segment is the previous end: push the ends only
            match s {
                Segment::Line(_, b) => poly.push(b),
                Segment::Quad(a, b, c) => {
                    let n = ((dist(a, b) + dist(b, c)) / tolerance).sqrt().ceil().clamp(1.0, 64.0) as u32;
                    for k in 1..=n {
                        let t = k as f32 / n as f32;
                        poly.push(lerp(lerp(a, b, t), lerp(b, c, t), t));
                    }
                }
                Segment::Cubic(a, b, c, d) => {
                    let n = ((dist(a, b) + dist(b, c) + dist(c, d)) / tolerance).sqrt().ceil().clamp(1.0, 64.0) as u32;
                    for k in 1..=n {
                        let t = k as f32 / n as f32;
                        let (ab, bc, cd) = (lerp(a, b, t), lerp(b, c, t), lerp(c, d, t));
                        poly.push(lerp(lerp(ab, bc, t), lerp(bc, cd, t), t));
                    }
                }
                Segment::Contour => {}
            }
        }
        // drop the closing duplicate and degenerate contours
        for p in &mut out {
            if p.len() > 1 && dist(p[0], *p.last().unwrap()) < 1e-6 {
                p.pop();
            }
            p.dedup_by(|a, b| dist(*a, *b) < 1e-6);
        }
        out.retain(|p| p.len() >= 3);
        out
    }

    /// MTSDF into `out` (RGBA floats, `[w, h]`, rows `stride` floats apart, row 0 at the top):
    /// pixel = `scale` * (shape + `translate`); `range` is the distance range in shape units.
    /// Values are 0.5 on the outline, above inside.
    pub fn mtsdf(&self, out: &mut [f32], [w, h]: [u32; 2], stride: usize, scale: f64, translate: [f64; 2], range: f64) {
        assert!(h == 0 || out.len() >= (h as usize - 1) * stride + 4 * w as usize);
        unsafe {
            se_shape_mtsdf(self.raw, out.as_mut_ptr(), w as i32, h as i32, stride as i32, scale, scale, translate[0], translate[1], range)
        };
    }
}

impl Drop for Shape {
    fn drop(&mut self) {
        unsafe { se_shape_free(self.raw) };
    }
}
