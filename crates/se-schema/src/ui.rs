//! Geometry and UI config (spec 11): generated meshes (`meshes/*.ron`), fonts (`fonts/*.ron`),
//! icon sets (`icons/*.ron`) and screens with their static strings (`ui/*.ron`). The engine
//! crates interpret them: se-render builds the meshes, se-ui the atlases and screens.
use crate::gameplay::{Value, tuple_file};
use serde::Deserialize;
use std::collections::BTreeMap;

// ---- meshes/*.ron (§3.1) -----------------------------------------------------------------------
tuple_file!(MeshesFile, MeshGen, "Meshes");

/// A 2D outline: points (counter-clockwise, y up) or a parametric shape.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub enum Outline {
    Points(Vec<(f32, f32)>),
    /// `points` spikes between radii `outer` and `inner`; odd vertices turned by `twist` radians.
    Star {
        points: u32,
        outer: f32,
        inner: f32,
        #[serde(default)]
        twist: f32,
    },
    /// A regular polygon of `sides` around the origin, a vertex on +y.
    Polygon {
        sides: u32,
        radius: f32,
    },
    Circle {
        radius: f32,
        #[serde(default = "default_segments")]
        segments: u32,
    },
    /// A rectangle with rounded corners (`radius`, `segments` per corner).
    RoundedRect {
        size: (f32, f32),
        radius: f32,
        #[serde(default = "default_corner")]
        segments: u32,
    },
}

fn default_segments() -> u32 {
    32
}
fn default_corner() -> u32 {
    4
}
fn default_lods() -> u32 {
    1
}
fn default_true() -> bool {
    true
}

/// A mesh generator (§3.1). Meshes point along +Z and stand on the XZ plane where it matters
/// (extrusions lie in XZ with height along Y).
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub enum MeshGen {
    Box {
        size: (f32, f32, f32),
    },
    RoundedBox {
        size: (f32, f32, f32),
        radius: f32,
        #[serde(default = "default_corner")]
        segments: u32,
    },
    Sphere {
        radius: f32,
        #[serde(default = "default_segments")]
        segments: u32,
        #[serde(default)]
        rings: Option<u32>,
        #[serde(default = "default_lods")]
        lods: u32,
    },
    Capsule {
        radius: f32,
        height: f32,
        #[serde(default = "default_segments")]
        segments: u32,
    },
    Plane {
        size: (f32, f32),
    },
    /// A prism over an outline in the XZ plane (outline y = +Z), `height` along Y; holes are
    /// further outlines inside the first.
    Extrude {
        #[serde(default)]
        points: Option<Vec<(f32, f32)>>,
        #[serde(default)]
        shape: Option<Outline>,
        #[serde(default)]
        holes: Vec<Outline>,
        height: f32,
        /// Flat normals (faceted, the default) or smooth side normals.
        #[serde(default = "default_true")]
        flat: bool,
    },
    /// A profile (x = radius, y = height) revolved about Y.
    Lathe {
        profile: Vec<(f32, f32)>,
        #[serde(default = "default_segments")]
        segments: u32,
    },
    /// A polyline in the XZ plane swept as a flat strip of `width` (and `height` if > 0).
    Ribbon {
        points: Vec<(f32, f32)>,
        width: f32,
        #[serde(default)]
        height: f32,
        #[serde(default)]
        closed: bool,
    },
    /// Text from a font's outlines (`fonts/`), extruded by `depth`, standing in the XY plane.
    Text3D {
        font: String,
        text: String,
        #[serde(default = "default_one")]
        size: f32,
        depth: f32,
        #[serde(default)]
        align: TextAlign,
    },
}

fn default_one() -> f32 {
    1.0
}

// ---- fonts/*.ron, icons/*.ron (§5.2) -----------------------------------------------------------
tuple_file!(FontsFile, FontCfg, "Fonts");

fn default_charset() -> Vec<(u32, u32)> {
    vec![(0x20, 0x7E), (0xA0, 0xFF)]
}
fn default_em() -> f32 {
    48.0
}
fn default_range() -> f32 {
    8.0
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FontCfg {
    /// Font file, relative to the project (or `engine:Name.ttf` for the engine's fonts).
    pub file: String,
    /// Codepoint ranges (inclusive); text holds Latin-1 (0..255) characters.
    #[serde(default = "default_charset")]
    pub charset: Vec<(u32, u32)>,
    /// Atlas texels per em.
    #[serde(default = "default_em")]
    pub em: f32,
    /// Distance range in texels: outlines and glow reach half of it beyond the glyph.
    #[serde(default = "default_range")]
    pub range: f32,
    /// Variation axes of a variable font (`"wght": 700.0`).
    #[serde(default)]
    pub axes: BTreeMap<String, f64>,
}

tuple_file!(IconsFile, IconSetCfg, "Icons");

fn default_icon_em() -> f32 {
    64.0
}
fn default_view() -> f32 {
    24.0
}

/// An icon set: SVG path data per icon in a `view` x `view` box (y down, like SVG).
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct IconSetCfg {
    #[serde(default = "default_view")]
    pub view: f32,
    #[serde(default = "default_icon_em")]
    pub em: f32,
    #[serde(default = "default_range")]
    pub range: f32,
    pub icons: BTreeMap<String, String>,
}

// ---- ui/*.ron (§6.5) ---------------------------------------------------------------------------
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields)]
#[serde(rename = "Ui")]
pub struct UiFile {
    /// Screens by name: their root widgets.
    #[serde(default)]
    pub screens: BTreeMap<String, Widget>,
    /// Static strings jobs write by id (`TEXT_<name>`).
    #[serde(default)]
    pub strings: BTreeMap<String, String>,
}

/// Where a widget sits in its parent: the anchor point (and the widget's pivot) or `Fill`.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor {
    #[default]
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
    /// Stretches over the parent; `inset` is the margin (left, top, right, bottom).
    Fill,
}

impl Anchor {
    /// The anchor point in the parent (0..1, y down), also the widget's pivot.
    pub fn point(self) -> (f32, f32) {
        match self {
            Anchor::TopLeft | Anchor::Fill => (0.0, 0.0),
            Anchor::Top => (0.5, 0.0),
            Anchor::TopRight => (1.0, 0.0),
            Anchor::Left => (0.0, 0.5),
            Anchor::Center => (0.5, 0.5),
            Anchor::Right => (1.0, 0.5),
            Anchor::BottomLeft => (0.0, 1.0),
            Anchor::Bottom => (0.5, 1.0),
            Anchor::BottomRight => (1.0, 1.0),
        }
    }
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VAlign {
    #[default]
    Top,
    Middle,
    Bottom,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Axis {
    #[default]
    Horizontal,
    Vertical,
}

fn white() -> (f32, f32, f32, f32) {
    (1.0, 1.0, 1.0, 1.0)
}
fn clear() -> (f32, f32, f32, f32) {
    (0.0, 0.0, 0.0, 0.0)
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PanelCfg {
    #[serde(default = "white")]
    pub color: (f32, f32, f32, f32),
    #[serde(default)]
    pub radius: f32,
    #[serde(default)]
    pub border: f32,
    #[serde(default = "clear")]
    pub border_color: (f32, f32, f32, f32),
    /// Shadow blur in pixels; the shadow shows when its color has alpha.
    #[serde(default)]
    pub shadow: f32,
    #[serde(default)]
    pub shadow_offset: (f32, f32),
    #[serde(default = "clear")]
    pub shadow_color: (f32, f32, f32, f32),
}

fn default_size() -> f32 {
    24.0
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TextCfg {
    pub font: String,
    /// Pixels per em.
    #[serde(default = "default_size")]
    pub size: f32,
    #[serde(default = "white")]
    pub color: (f32, f32, f32, f32),
    #[serde(default)]
    pub align: TextAlign,
    #[serde(default)]
    pub valign: VAlign,
    /// Wraps at the widget's width (at spaces).
    #[serde(default)]
    pub wrap: bool,
    /// Outline and glow widths in em.
    #[serde(default)]
    pub outline: f32,
    #[serde(default = "clear")]
    pub outline_color: (f32, f32, f32, f32),
    #[serde(default)]
    pub glow: f32,
    #[serde(default = "clear")]
    pub glow_color: (f32, f32, f32, f32),
    /// The initial text (Latin-1, at most 64 characters).
    #[serde(default)]
    pub string: String,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct IconCfg {
    /// Icon set (`icons/`) and icon name.
    pub set: String,
    pub icon: String,
    #[serde(default = "white")]
    pub color: (f32, f32, f32, f32),
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ImageCfg {
    /// A texture the host named (`Ui::name_texture`).
    pub texture: String,
    #[serde(default = "full_uv")]
    pub uv: (f32, f32, f32, f32),
    #[serde(default = "white")]
    pub color: (f32, f32, f32, f32),
}

fn full_uv() -> (f32, f32, f32, f32) {
    (0.0, 0.0, 1.0, 1.0)
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StackCfg {
    #[serde(default)]
    pub axis: Axis,
    #[serde(default)]
    pub spacing: f32,
    /// Size of every item (children are placed in order).
    pub item: (f32, f32),
}

fn default_alpha() -> f32 {
    1.0
}
fn default_repeat() -> u32 {
    1
}

/// One widget of a screen (§6.5): a UI entity with its children.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Widget {
    /// Found as `screen.name.child` (`Ui::find`).
    #[serde(default)]
    pub name: Option<String>,
    /// The pattern to spawn (it must have the UI components the widget sets); by default the UI
    /// module's pattern for its parts.
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub anchor: Anchor,
    /// Pixels from the anchor point (y down).
    #[serde(default)]
    pub offset: (f32, f32),
    #[serde(default)]
    pub size: (f32, f32),
    /// `Fill` margins: left, top, right, bottom.
    #[serde(default)]
    pub inset: (f32, f32, f32, f32),
    /// Draw layer of a screen (higher on top).
    #[serde(default)]
    pub layer: u32,
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Children are clipped to this widget.
    #[serde(default)]
    pub clip: bool,
    #[serde(default = "default_alpha")]
    pub alpha: f32,
    #[serde(default)]
    pub panel: Option<PanelCfg>,
    #[serde(default)]
    pub text: Option<TextCfg>,
    #[serde(default)]
    pub icon: Option<IconCfg>,
    #[serde(default)]
    pub image: Option<ImageCfg>,
    #[serde(default)]
    pub stack: Option<StackCfg>,
    /// Other fields of the widget's pattern (`"HudBind.slot": 1`), like template values.
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    /// Spawns this many copies (siblings in order: `{i}` in values and names is the index).
    #[serde(default = "default_repeat")]
    pub repeat: u32,
    #[serde(default)]
    pub children: Vec<Widget>,
}
