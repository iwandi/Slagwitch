//! U0 exit test (spec 11 §9): an atlas of the engine font holds every printable ASCII glyph in
//! non-overlapping cells, its distance field is inside where the glyph is and outside around it,
//! and a second build loads from the cache.
use se_font::{IconSpec, font_atlas, icon_atlas};
use std::time::Instant;

fn median(p: &[u8]) -> u8 {
    p[0].max(p[1]).min(p[0].min(p[1]).max(p[2]))
}

fn texel(a: &se_font::Atlas, x: u32, y: u32) -> &[u8] {
    let i = ((y * a.width + x) * 4) as usize;
    &a.pixels[i..i + 4]
}

#[test]
fn ascii_atlas() {
    let font = std::fs::read(se_font::engine_fonts().join("Orbitron.ttf")).unwrap();
    let cache = std::env::temp_dir().join(format!("se-font-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let t0 = Instant::now();
    let a = font_atlas(&font, &[(0x20, 0x7E)], 48.0, 8.0, &[], Some(&cache)).unwrap();
    let built = t0.elapsed();
    let missing: Vec<char> = (0x20u32..=0x7E).filter(|&c| a.glyph(c).is_none()).filter_map(char::from_u32).collect();
    // Orbitron has no caret
    assert_eq!(missing, ['^'], "every printable ASCII codepoint the font has is in the atlas");
    assert!(a.width.is_power_of_two() && a.height.is_power_of_two());
    assert!(a.metrics.ascender > 0.5 && a.metrics.descender < 0.0 && a.metrics.line_height > 0.9);
    let space = a.glyph(' ' as u32).unwrap();
    assert!(space.advance > 0.1 && space.uv == [0.0; 4]);
    let mut cells = Vec::new();
    for g in a.glyphs.iter().filter(|g| g.key != ' ' as u32) {
        let [x0, y0, x1, y1] = g.uv.map(|v| v as u32);
        assert!(x1 > x0 && y1 > y0 && x1 <= a.width && y1 <= a.height, "glyph {} has a cell", g.key);
        // the padding around the outline is outside
        for (x, y) in [(x0, y0), (x1 - 1, y0), (x0, y1 - 1), (x1 - 1, y1 - 1)] {
            assert!(median(texel(&a, x, y)) < 100 && texel(&a, x, y)[3] < 100, "corner of glyph {} is outside", g.key);
        }
        // the cell's size matches its plane bounds
        assert!(((g.plane[2] - g.plane[0]) * a.em - (x1 - x0) as f32).abs() < 0.01);
        cells.push((x0, y0, x1, y1));
    }
    for (i, a) in cells.iter().enumerate() {
        for b in &cells[..i] {
            assert!(a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1, "cells overlap");
        }
    }
    // the middle of the bar of 'I' and of the dot '.' are inside
    for c in ['I', '.', '-'] {
        let g = a.glyph(c as u32).unwrap();
        let (x, y) = (((g.uv[0] + g.uv[2]) / 2.0) as u32, ((g.uv[1] + g.uv[3]) / 2.0) as u32);
        assert!(median(texel(&a, x, y)) > 150, "middle of '{c}' is inside");
    }
    // the hole of 'O' is outside
    let o = a.glyph('O' as u32).unwrap();
    let (x, y) = (((o.uv[0] + o.uv[2]) / 2.0) as u32, ((o.uv[1] + o.uv[3]) / 2.0) as u32);
    assert!(median(texel(&a, x, y)) < 100, "the hole of 'O' is outside");

    let t1 = Instant::now();
    let b = font_atlas(&font, &[(0x20, 0x7E)], 48.0, 8.0, &[], Some(&cache)).unwrap();
    let loaded = t1.elapsed();
    assert_eq!(a, b, "the cache returns the same atlas");
    println!("built in {built:?}, loaded from the cache in {loaded:?}, {}x{}, {} kerning pairs", a.width, a.height, a.kerning.len());
    let _ = std::fs::remove_dir_all(&cache);
}

#[test]
fn variable_font_axis() {
    let font = std::fs::read(se_font::engine_fonts().join("Orbitron.ttf")).unwrap();
    let thin = font_atlas(&font, &[(0x49, 0x49)], 32.0, 4.0, &[], None).unwrap();
    let bold = font_atlas(&font, &[(0x49, 0x49)], 32.0, 4.0, &[("wght".into(), 900.0)], None).unwrap();
    let w = |a: &se_font::Atlas| a.glyphs[0].plane[2] - a.glyphs[0].plane[0];
    assert!(w(&bold) > w(&thin) * 1.2, "the bold 'I' is wider: {} vs {}", w(&bold), w(&thin));
    assert!(font_atlas(&font, &[(0x49, 0x49)], 32.0, 4.0, &[("zzzz".into(), 1.0)], None).is_err());
}

#[test]
fn icons() {
    let icons = vec![
        IconSpec { name: "box".into(), path: "M2 2 H22 V22 H2 Z".into(), view: 24.0 },
        IconSpec {
            name: "ring".into(),
            path: "M12 2 A10 10 0 1 1 12 22 A10 10 0 1 1 12 2 Z M12 7 A5 5 0 1 0 12 17 A5 5 0 1 0 12 7 Z".into(),
            view: 24.0,
        },
    ];
    let a = icon_atlas(&icons, 64.0, 8.0, None).unwrap();
    assert_eq!(a.glyphs.len(), 2);
    let center = |g: &se_font::AtlasGlyph| texel(&a, ((g.uv[0] + g.uv[2]) / 2.0) as u32, ((g.uv[1] + g.uv[3]) / 2.0) as u32).to_vec();
    assert!(median(&center(&a.glyphs[0])) > 150, "the box is filled");
    assert!(median(&center(&a.glyphs[1])) < 100, "the ring has a hole");
    // the box spans 2/24 .. 22/24 of the icon box, plus the range padding
    let p = a.glyphs[0].plane;
    assert!((p[0] - (2.0 / 24.0 - 5.0 / 64.0)).abs() < 0.02 && p[2] > 22.0 / 24.0);
}
