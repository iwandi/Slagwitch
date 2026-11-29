//! Slang-Eng UI (spec 11 §5–§6): fonts and icon sets become SDF atlases in the fabric, screens
//! (`ui/*.ron`) become UI entities, Slang jobs lay them out and fill them, the renderer's UI pass
//! draws them. Load-time work allocates; `set_text` and `set_screen` do not.
//!
//! Host order: `Ui::new` → `prepare_fabric` (atlases) → jobs built with `prelude` → `install`
//! (after the runtime exists) → `spawn_screen`. The layout is the GPU job `ui_layout` (spec 12
//! §5): the renderer runs it (`Renderer::load_gpu_jobs`) at its own screen size.
use se_exec::JobId;
use se_exec::game::write_bytes;
use se_exec::runtime::Runtime;
use se_fabric::{Fabric, FieldRef, Handle};
use se_game::Game;
use se_render::geometry::TextOutline;
use se_render::{SdfAtlasRecord, SdfGlyphRecord, SdfKerningRecord};
use se_schema::Project;
use se_schema::gameplay::Value;
use se_schema::ui::{Anchor, Axis, FontCfg, IconSetCfg, TextAlign, VAlign, Widget};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// Characters a `UiText` holds (four per word in `c0..c3`).
pub const TEXT_CHARS: usize = 64;

/// The UI module directory (`Engine(modules: [...])` names it relative to the project).
pub fn module_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("ui")
}

/// The UI module's job files (the GPU job `ui_layout`, phase `ui`).
pub fn module_jobs() -> Vec<PathBuf> {
    vec![module_dir().join("jobs/ui.slang")]
}

/// The UI module's job files with the layout on the CPU (`ui_layout` as a CPU job writing the
/// mirrored `UiLayout` through records); the host sets the view each frame (`Ui::set_view`).
pub fn module_jobs_cpu() -> Vec<PathBuf> {
    vec![module_dir().join("jobs/ui_cpu.slang")]
}

/// Text as `UiText` holds it: Latin-1 bytes (others become '?'), four per word, at most 64.
pub fn encode_text(s: &str) -> (u32, [[u32; 4]; 4]) {
    let mut words = [[0u32; 4]; 4];
    let mut n = 0usize;
    for ch in s.chars().take(TEXT_CHARS) {
        let b = if (ch as u32) < 256 { ch as u32 } else { '?' as u32 };
        words[n >> 4][(n >> 2) & 3] |= b << ((n & 3) * 8);
        n += 1;
    }
    (n as u32, words)
}

/// The text of a `UiText`'s words.
pub fn decode_text(len: u32, words: &[[u32; 4]; 4]) -> String {
    (0..(len as usize).min(TEXT_CHARS))
        .map(|i| char::from_u32((words[i >> 4][(i >> 2) & 3] >> ((i & 3) * 8)) & 0xFF).unwrap_or('?'))
        .collect()
}

fn ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// Field refs of the UI components.
#[derive(Clone, Copy)]
struct Fields {
    anchor_min: FieldRef,
    anchor_max: FieldRef,
    offset_min: FieldRef,
    offset_max: FieldRef,
    order: FieldRef,
    layer: FieldRef,
    visible: FieldRef,
    clip: FieldRef,
    alpha: FieldRef,
    text_len: FieldRef,
    text_c: [FieldRef; 4],
}

impl Fields {
    fn of(f: &Fabric) -> Result<Fields, String> {
        let r = |p: &str| f.field(p).ok_or_else(|| format!("UI field {p} missing: add the UI module (se-ui/ui) to engine.ron"));
        Ok(Fields {
            anchor_min: r("UiRect.anchor_min")?,
            anchor_max: r("UiRect.anchor_max")?,
            offset_min: r("UiRect.offset_min")?,
            offset_max: r("UiRect.offset_max")?,
            order: r("UiNode.order")?,
            layer: r("UiNode.layer")?,
            visible: r("UiNode.visible")?,
            clip: r("UiNode.clip")?,
            alpha: r("UiNode.alpha")?,
            text_len: r("UiText.len")?,
            text_c: [r("UiText.c0")?, r("UiText.c1")?, r("UiText.c2")?, r("UiText.c3")?],
        })
    }
}

/// The UI of one running project.
pub struct Ui {
    fonts: Vec<(String, FontCfg)>,
    icon_sets: Vec<(String, IconSetCfg)>,
    strings: Vec<(String, String)>,
    screens: BTreeMap<String, Widget>,
    /// Atlas ids (SdfAtlas) of the fonts and icon sets, by name.
    font_ids: BTreeMap<String, u32>,
    icon_ids: BTreeMap<String, u32>,
    textures: BTreeMap<String, u32>,
    /// Font file bytes by font name (glyph outlines for `Text3D` meshes).
    font_bytes: BTreeMap<String, Vec<u8>>,
    names: BTreeMap<String, Handle>,
    roots: BTreeMap<String, Handle>,
    fields: Option<Fields>,
    rel: Option<u32>,
    /// The CPU layout job, when the project uses `module_jobs_cpu`.
    cpu_layout: Option<JobId>,
}

impl Ui {
    /// The UI config of a loaded project: fonts, icon sets, screens, strings.
    pub fn new(p: &Project) -> Ui {
        Ui {
            fonts: p.fonts.iter().map(|d| (d.name.clone(), d.def.clone())).collect(),
            icon_sets: p.icons.iter().map(|d| (d.name.clone(), d.def.clone())).collect(),
            strings: p.strings.iter().map(|d| (d.name.clone(), d.def.clone())).collect(),
            screens: p.screens.iter().map(|d| (d.name.clone(), d.def.clone())).collect(),
            font_ids: BTreeMap::new(),
            icon_ids: BTreeMap::new(),
            textures: BTreeMap::new(),
            font_bytes: BTreeMap::new(),
            names: BTreeMap::new(),
            roots: BTreeMap::new(),
            fields: None,
            rel: None,
            cpu_layout: None,
        }
    }

    /// The bytes of a font's file (`engine:` names the engine's fonts).
    fn read_font(cfg: &FontCfg) -> Result<Vec<u8>, String> {
        let path = match cfg.file.strip_prefix("engine:") {
            Some(n) => se_font::engine_fonts().join(n),
            None => PathBuf::from(&cfg.file),
        };
        std::fs::read(&path).map_err(|e| format!("font {}: {e}", path.display()))
    }

    /// Builds the SDF atlases of the fonts and icon sets (from `cache` when their inputs are
    /// unchanged) and stores them in the fabric. Before the jobs are built: `prelude` names them.
    pub fn prepare_fabric(&mut self, f: &mut Fabric, cache: Option<&Path>) -> Result<(), String> {
        for (name, cfg) in &self.fonts {
            let bytes = Self::read_font(cfg)?;
            let axes: Vec<(String, f64)> = cfg.axes.iter().map(|(k, v)| (k.clone(), *v)).collect();
            let a =
                se_font::font_atlas(&bytes, &cfg.charset, cfg.em, cfg.range, &axes, cache).map_err(|e| format!("font \"{name}\": {e}"))?;
            self.font_ids.insert(name.clone(), store_atlas(f, &a)?);
            self.font_bytes.insert(name.clone(), bytes);
        }
        for (name, set) in &self.icon_sets {
            let icons: Vec<se_font::IconSpec> =
                set.icons.iter().map(|(n, p)| se_font::IconSpec { name: n.clone(), path: p.clone(), view: set.view }).collect();
            let a = se_font::icon_atlas(&icons, set.em, set.range, cache).map_err(|e| format!("icon set \"{name}\": {e}"))?;
            self.icon_ids.insert(name.clone(), store_atlas(f, &a)?);
        }
        Ok(())
    }

    /// The atlas id of font `name`.
    pub fn font(&self, name: &str) -> Option<u32> {
        self.font_ids.get(name).copied()
    }

    /// The atlas id of icon set `set` and the index of its icon `icon`.
    pub fn icon(&self, set: &str, icon: &str) -> Option<(u32, u32)> {
        let (_, cfg) = self.icon_sets.iter().find(|(n, _)| n == set)?;
        Some((*self.icon_ids.get(set)?, cfg.icons.keys().position(|k| k == icon)? as u32))
    }

    /// Names a texture for screens (`image: (texture: "name")`).
    pub fn name_texture(&mut self, name: &str, id: u32) {
        self.textures.insert(name.into(), id);
    }

    /// Glyph outlines of a font as closed polylines (em units, y up), the pen advancing per
    /// glyph with kerning; for 3D text meshes.
    pub fn text_outline(&self, font: &str, text: &str, tolerance: f32) -> Result<TextOutline, String> {
        let bytes = self.font_bytes.get(font).ok_or_else(|| format!("no font \"{font}\" (fonts/*.ron)"))?;
        let cfg = &self.fonts.iter().find(|(n, _)| n == font).unwrap().1;
        let mut fnt = se_font::Font::open(bytes)?;
        for (k, v) in &cfg.axes {
            fnt.set_axis(k, *v)?;
        }
        let (mut out, mut x) = (Vec::new(), 0f32);
        let chars: Vec<char> = text.chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            if let Some((shape, adv)) = fnt.glyph(c as u32) {
                for poly in shape.polylines(tolerance) {
                    out.push(poly.into_iter().map(|p| [p[0] + x, p[1]]).collect());
                }
                x += adv + chars.get(i + 1).map_or(0.0, |&n| fnt.kerning(c as u32, n as u32));
            }
        }
        Ok((out, x))
    }

    /// Slang the jobs see (append to the gameplay prelude): `FONT_<name>`, `ICONS_<set>` and
    /// `ICON_<set>_<icon>` ids, `TEXT_<name>` strings and the `UiString` helpers that build text
    /// and write it only through records (`ui_set_text`).
    pub fn prelude(&self) -> String {
        let mut out = String::from("\n// ---- UI (spec 11 §6.4) ----\n");
        for (name, id) in &self.font_ids {
            if ident(name) {
                writeln!(out, "public static const uint FONT_{name} = {id}u;").unwrap();
            }
        }
        for (set, cfg) in &self.icon_sets {
            if let (true, Some(id)) = (ident(set), self.icon_ids.get(set)) {
                writeln!(out, "public static const uint ICONS_{set} = {id}u;").unwrap();
                for (k, icon) in cfg.icons.keys().enumerate() {
                    if ident(icon) {
                        writeln!(out, "public static const uint ICON_{set}_{icon} = {k}u;").unwrap();
                    }
                }
            }
        }
        for (k, (name, _)) in self.strings.iter().enumerate() {
            if ident(name) {
                writeln!(out, "public static const uint TEXT_{name} = {k}u;").unwrap();
            }
        }
        out.push_str(UI_HELPERS);
        out.push_str("public void ui_push_text(inout UiString s, uint text)\n{\n    switch (text)\n    {\n");
        for (k, (_, text)) in self.strings.iter().enumerate() {
            let (n, w) = encode_text(text);
            writeln!(
                out,
                "    case {k}u: ui_push_words(s, uint4({}u, {}u, {}u, {}u), uint4({}u, {}u, {}u, {}u), uint4({}u, {}u, {}u, {}u), uint4({}u, {}u, {}u, {}u), {n}u); break;",
                w[0][0], w[0][1], w[0][2], w[0][3], w[1][0], w[1][1], w[1][2], w[1][3], w[2][0], w[2][1], w[2][2], w[2][3], w[3][0], w[3][1], w[3][2], w[3][3]
            )
            .unwrap();
        }
        out.push_str("    default: break;\n    }\n}\n");
        out
    }

    /// Finds the layout job and the hierarchy relation; after the runtime is built.
    pub fn install(&mut self, rt: &mut Runtime, game: &Game) -> Result<(), String> {
        self.fields = Some(Fields::of(rt.fabric())?);
        self.cpu_layout = rt.executor().job_id("ui_layout").ok();
        if self.cpu_layout.is_none() && !rt.executor().gpu_jobs().jobs.iter().any(|j| j.name == "ui_layout") {
            return Err("no job ui_layout: add se_ui::module_jobs() (or module_jobs_cpu()) and the \"ui\" phase".into());
        }
        self.rel = game.gameplay.relations.iter().position(|(n, _)| n == "ui_children").map(|k| k as u32);
        if self.rel.is_none() {
            return Err("no relation ui_children: add the UI module (se-ui/ui)".into());
        }
        Ok(())
    }

    /// The screen size and view-projection rows (`se_render::view_projection`) the CPU layout
    /// starts from; nothing with the GPU layout (it takes the renderer's).
    pub fn set_view(&mut self, rt: &mut Runtime, width: u32, height: u32, vp: &[[f32; 4]; 4]) {
        let Some(j) = self.cpu_layout else { return };
        let ex = rt.executor_mut();
        let _ = ex.set_uniform(j, "screen", [width as f32, height as f32]);
        for (r, row) in vp.iter().enumerate() {
            let _ = ex.set_uniform(j, &format!("vp{r}"), *row);
        }
    }

    /// Spawns screen `name` now (between frames): its widgets in their hierarchy. Returns its
    /// root. Widgets are found by `screen.name.child` (`find`).
    pub fn spawn_screen(&mut self, rt: &mut Runtime, game: &Game, name: &str) -> Result<Handle, String> {
        let w = self.screens.get(name).cloned().ok_or_else(|| format!("no screen \"{name}\" (ui/*.ron)"))?;
        if self.fields.is_none() {
            return Err("Ui::install first".into());
        }
        let roots = self.spawn_widget(rt, game, &w, Handle::NULL, 0, name)?;
        let root = roots[0];
        self.roots.insert(name.into(), root);
        Ok(root)
    }

    /// Despawns screen `name` at the next frame's sync point (its widgets with it).
    pub fn despawn_screen(&mut self, rt: &mut Runtime, name: &str) {
        if let Some(h) = self.roots.remove(name) {
            rt.commands().despawn(h);
            let prefix = format!("{name}.");
            self.names.retain(|k, _| k != name && !k.starts_with(&prefix));
        }
    }

    /// The widget at `path` (`"hud"`, `"hud.p1"`, `"hud.lives.life2"`).
    pub fn find(&self, path: &str) -> Option<Handle> {
        self.names.get(path).copied()
    }

    /// Sets the text of a widget between frames (change-tracked, no structural edit); false if it
    /// has no `UiText`.
    pub fn set_text(&self, rt: &mut Runtime, h: Handle, text: &str) -> bool {
        let Some(fs) = self.fields else { return false };
        let (n, w) = encode_text(text);
        if !rt.write(h.id(), fs.text_len, n) {
            return false;
        }
        for (k, fr) in fs.text_c.iter().enumerate() {
            rt.write(h.id(), *fr, w[k]);
        }
        true
    }

    /// The text a widget shows.
    pub fn text(&self, rt: &Runtime, h: Handle) -> Option<String> {
        let fs = self.fields?;
        let n = rt.fabric().read::<u32>(h.id(), fs.text_len)?;
        let mut w = [[0u32; 4]; 4];
        for (k, fr) in fs.text_c.iter().enumerate() {
            w[k] = rt.fabric().read::<[u32; 4]>(h.id(), *fr)?;
        }
        Some(decode_text(n, &w))
    }

    fn spawn_widget(
        &mut self,
        rt: &mut Runtime,
        game: &Game,
        w: &Widget,
        parent: Handle,
        first_order: u32,
        path: &str,
    ) -> Result<Vec<Handle>, String> {
        let fs = self.fields.unwrap();
        let rel = self.rel.unwrap();
        let pattern = match &w.pattern {
            Some(p) => p.clone(),
            None => match (w.panel.is_some(), w.text.is_some(), w.icon.is_some(), w.image.is_some()) {
                (true, true, false, false) => "ui_label",
                (true, false, false, false) => "ui_panel",
                (false, true, false, false) => "ui_text",
                (false, false, true, false) => "ui_icon",
                (false, false, false, true) => "ui_image",
                (false, false, false, false) => "ui_node",
                _ => return Err(format!("widget {path}: give a pattern for this combination of panel, text, icon and image")),
            }
            .to_string(),
        };
        let pid = rt.fabric().schema().find_pattern(&pattern).ok_or_else(|| format!("widget {path}: no pattern \"{pattern}\""))?;
        let mut out = Vec::new();
        for i in 0..w.repeat.max(1) {
            let mut ids = Vec::new();
            rt.fabric_mut().spawn(pid, 1, |r| ids.extend(r)).map_err(|e| format!("widget {path}: {e:?}"))?;
            let id = ids[0];
            let h = rt.fabric().handle(id);
            // the path of this copy (the root is the screen's name); names may carry the index
            let sub = match &w.name {
                _ if parent == Handle::NULL => path.to_string(),
                Some(n) => format!("{path}.{}", n.replace("{i}", &i.to_string())),
                None => format!("{path}.#{}", first_order + i),
            };
            let f = rt.fabric_mut();
            let wr = |f: &mut Fabric, fr: FieldRef, v: &[u8], what: &str| -> Result<(), String> {
                if write_bytes(f, id, fr, v) { Ok(()) } else { Err(format!("widget {sub}: pattern {pattern} has no {what}")) }
            };
            // the rect: anchor point = pivot, or stretched with insets
            let (amin, amax, omin, omax) = if w.anchor == Anchor::Fill {
                ([0.0f32, 0.0], [1.0f32, 1.0], [w.inset.0, w.inset.1], [-w.inset.2, -w.inset.3])
            } else {
                let (ax, ay) = w.anchor.point();
                let o = [w.offset.0 - ax * w.size.0, w.offset.1 - ay * w.size.1];
                ([ax, ay], [ax, ay], o, [o[0] + w.size.0, o[1] + w.size.1])
            };
            wr(f, fs.anchor_min, bytes(&amin), "UiRect")?;
            wr(f, fs.anchor_max, bytes(&amax), "UiRect")?;
            wr(f, fs.offset_min, bytes(&omin), "UiRect")?;
            wr(f, fs.offset_max, bytes(&omax), "UiRect")?;
            wr(f, fs.order, bytes(&[first_order + i]), "UiNode")?;
            wr(f, fs.layer, bytes(&[w.layer]), "UiNode")?;
            wr(f, fs.visible, bytes(&[w.visible as u32]), "UiNode")?;
            wr(f, fs.clip, bytes(&[w.clip as u32]), "UiNode")?;
            wr(f, fs.alpha, bytes(&[w.alpha]), "UiNode")?;
            let set = |f: &mut Fabric, path: &str, v: &[u8]| -> Result<(), String> {
                let fr = f.field(path).ok_or_else(|| format!("no field {path}"))?;
                wr(f, fr, v, path)
            };
            let c4 = |c: (f32, f32, f32, f32)| [c.0, c.1, c.2, c.3];
            if let Some(p) = &w.panel {
                set(f, "UiStyle.color", bytes(&c4(p.color)))?;
                set(f, "UiStyle.radius", bytes(&[p.radius]))?;
                set(f, "UiStyle.border", bytes(&[p.border]))?;
                set(f, "UiStyle.border_color", bytes(&c4(p.border_color)))?;
                set(f, "UiStyle.shadow", bytes(&[p.shadow]))?;
                set(f, "UiStyle.shadow_offset", bytes(&[p.shadow_offset.0, p.shadow_offset.1]))?;
                set(f, "UiStyle.shadow_color", bytes(&c4(p.shadow_color)))?;
            }
            if let Some(t) = &w.text {
                let font = *self.font_ids.get(&t.font).ok_or_else(|| format!("widget {sub}: no font \"{}\"", t.font))?;
                let align = (match t.align {
                    TextAlign::Left => 0u32,
                    TextAlign::Center => 1,
                    TextAlign::Right => 2,
                }) | (match t.valign {
                    VAlign::Top => 0u32,
                    VAlign::Middle => 1,
                    VAlign::Bottom => 2,
                }) << 2;
                set(f, "UiText.font", bytes(&[font]))?;
                set(f, "UiText.size", bytes(&[t.size]))?;
                set(f, "UiText.color", bytes(&c4(t.color)))?;
                set(f, "UiText.align", bytes(&[align]))?;
                set(f, "UiText.wrap", bytes(&[t.wrap as u32]))?;
                set(f, "UiText.outline", bytes(&[t.outline]))?;
                set(f, "UiText.outline_color", bytes(&c4(t.outline_color)))?;
                set(f, "UiText.glow", bytes(&[t.glow]))?;
                set(f, "UiText.glow_color", bytes(&c4(t.glow_color)))?;
                let (n, words) = encode_text(&t.string.replace("{i}", &i.to_string()));
                set(f, "UiText.len", bytes(&[n]))?;
                for (k, c) in ["UiText.c0", "UiText.c1", "UiText.c2", "UiText.c3"].iter().enumerate() {
                    set(f, c, bytes(&words[k]))?;
                }
            }
            if let Some(ic) = &w.icon {
                let (atlas, icon) = self.icon(&ic.set, &ic.icon).ok_or_else(|| format!("widget {sub}: no icon {}.{}", ic.set, ic.icon))?;
                set(f, "UiIcon.atlas", bytes(&[atlas]))?;
                set(f, "UiIcon.icon", bytes(&[icon]))?;
                set(f, "UiIcon.color", bytes(&c4(ic.color)))?;
            }
            if let Some(im) = &w.image {
                let tex = *self
                    .textures
                    .get(&im.texture)
                    .ok_or_else(|| format!("widget {sub}: no texture \"{}\" (Ui::name_texture)", im.texture))?;
                set(f, "UiImage.texture", bytes(&[tex]))?;
                set(f, "UiImage.uv", bytes(&c4(im.uv)))?;
                set(f, "UiImage.color", bytes(&c4(im.color)))?;
            }
            if let Some(s) = &w.stack {
                let axis = match s.axis {
                    Axis::Horizontal => 1u32,
                    Axis::Vertical => 2,
                };
                set(f, "UiStack.axis", bytes(&[axis]))?;
                set(f, "UiStack.spacing", bytes(&[s.spacing]))?;
                set(f, "UiStack.item", bytes(&[s.item.0, s.item.1]))?;
            }
            for (fpath, v) in &w.values {
                let v = match v {
                    Value::Text(t) if t == "{i}" => Value::Int(i as i64),
                    v => game.resolve(v)?,
                };
                let fr = f.field(fpath).ok_or_else(|| format!("widget {sub}: no field {fpath}"))?;
                let b = se_game::encode(&v, fr).map_err(|e| format!("widget {sub}, {fpath}: {e}"))?;
                wr(f, fr, &b, fpath)?;
            }
            if parent != Handle::NULL {
                rt.attach(h, parent, rel).map_err(|e| format!("widget {sub}: {e:?}"))?;
            }
            self.names.insert(sub.clone(), h);
            let mut order = 0;
            for c in &w.children {
                let n = c.repeat.max(1);
                self.spawn_widget(rt, game, c, h, order, &sub)?;
                order += n;
            }
            out.push(h);
        }
        Ok(out)
    }
}

/// Glyph outlines for `Text3D` meshes (`se_render::geometry::build_meshes`).
impl se_render::geometry::OutlineSource for Ui {
    fn text_outline(&self, font: &str, text: &str, tolerance: f32) -> Result<TextOutline, String> {
        Ui::text_outline(self, font, text, tolerance)
    }
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, size_of_val(v)) }
}

/// Stores a built atlas as fabric assets (texture, glyphs, kerning, the atlas record).
pub fn store_atlas(f: &mut Fabric, a: &se_font::Atlas) -> Result<u32, String> {
    let glyphs: Vec<SdfGlyphRecord> =
        a.glyphs.iter().map(|g| SdfGlyphRecord { key: g.key, advance: g.advance, plane: g.plane, uv: g.uv }).collect();
    let kerning: Vec<SdfKerningRecord> = a.kerning.iter().map(|&(x, y, k)| SdfKerningRecord { pair: x << 16 | y, k }).collect();
    let rec = SdfAtlasRecord {
        em: a.em,
        range: a.range,
        ascender: a.metrics.ascender,
        descender: a.metrics.descender,
        line_height: a.metrics.line_height,
        ..Default::default()
    };
    se_render::store_sdf_atlas(f, a.width, a.height, &a.pixels, &glyphs, &kerning, rec)
}

/// Text helpers of the prelude (spec 11 §6.4): build a `UiString`, compare it with what a
/// `UiText` shows, write it with records only when it differs.
const UI_HELPERS: &str = r#"
public struct UiString
{
    public uint4 c[4];
    public uint len;
};

public UiString ui_string()
{
    UiString s;
    s.c[0] = uint4(0u);
    s.c[1] = uint4(0u);
    s.c[2] = uint4(0u);
    s.c[3] = uint4(0u);
    s.len = 0u;
    return s;
}

// Appends a Latin-1 character (up to 64).
public void ui_push(inout UiString s, uint ch)
{
    if (s.len >= 64u)
        return;
    uint i = s.len;
    s.c[i >> 4][(i >> 2) & 3u] |= (ch & 0xFFu) << ((i & 3u) * 8u);
    s.len = i + 1u;
}

// Appends `n` characters packed like UiText (static strings).
public void ui_push_words(inout UiString s, uint4 w0, uint4 w1, uint4 w2, uint4 w3, uint n)
{
    uint4 w[4] = { w0, w1, w2, w3 };
    for (uint i = 0u; i < n; ++i)
        ui_push(s, (w[i >> 4][(i >> 2) & 3u] >> ((i & 3u) * 8u)) & 0xFFu);
}

// Appends `v` in decimal, at least `digits` digits (zero padded).
public void ui_push_uint(inout UiString s, uint v, uint digits = 1u)
{
    uint d[10];
    uint n = 0u;
    do
    {
        d[n] = v % 10u;
        v /= 10u;
        n += 1u;
    } while (v != 0u && n < 10u);
    for (uint k = n; k < min(digits, 10u); ++k)
        ui_push(s, 48u);
    for (uint k = n; k > 0u; --k)
        ui_push(s, 48u + d[k - 1u]);
}

// Appends `v` with thousands separators.
public void ui_push_grouped(inout UiString s, uint v, uint sep = 44u)
{
    uint d[10];
    uint n = 0u;
    do
    {
        d[n] = v % 10u;
        v /= 10u;
        n += 1u;
    } while (v != 0u && n < 10u);
    for (uint k = n; k > 0u; --k)
    {
        ui_push(s, 48u + d[k - 1u]);
        if (k > 1u && (k - 1u) % 3u == 0u)
            ui_push(s, sep);
    }
}

public bool ui_same(UiText t, UiString s)
{
    return t.len == s.len && all(t.c0 == s.c[0]) && all(t.c1 == s.c[1]) && all(t.c2 == s.c[2]) && all(t.c3 == s.c[3]);
}

// Writes `s` into the UiText of `h` at the sync point (5 records).
public void ui_set_text(WorldCommands world, uint64_t h, UiString s)
{
    world.set(h, FIELD_UiText_len, s.len);
    world.set(h, FIELD_UiText_c0, s.c[0]);
    world.set(h, FIELD_UiText_c1, s.c[1]);
    world.set(h, FIELD_UiText_c2, s.c[2]);
    world.set(h, FIELD_UiText_c3, s.c[3]);
}

// Writes `s` if `t` (the current text of `h`) shows something else; true if it wrote.
public bool ui_update_text(WorldCommands world, uint64_t h, UiText t, UiString s)
{
    if (ui_same(t, s))
        return false;
    ui_set_text(world, h, s);
    return true;
}
"#;
