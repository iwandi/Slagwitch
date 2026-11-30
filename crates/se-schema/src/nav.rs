//! Navigation maps (spec 13 §2): ASCII grids in `maps/*.ron`, read by se-nav (navmesh) and games
//! (tags such as tower sites).
use crate::gameplay::tuple_file;
use serde::Deserialize;
use std::collections::BTreeMap;

tuple_file!(MapsFile, MapCfg, "Maps");

fn default_cell() -> f32 {
    1.0
}

/// What a map character means (beyond the built-in `#`, `.`, `,`, `S`, `E`).
#[derive(Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct TileCfg {
    /// Walkable with this cost (at least 1); blocked when absent.
    #[serde(default)]
    pub walk: Option<f32>,
    /// A name the game reads (`Map::tagged`).
    #[serde(default)]
    pub tag: Option<String>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MapCfg {
    /// Cell size in world units.
    #[serde(default = "default_cell")]
    pub cell: f32,
    /// Rows of characters, the first at -Z.
    pub rows: Vec<String>,
    #[serde(default)]
    pub legend: BTreeMap<String, TileCfg>,
    /// Tuning values filled from the map when it is the active one (spec 14 §9 K3): tuning path
    /// -> `"cell:<char>.<k>"` (the k-th such cell's center; past the last: the last),
    /// `"count:<char>"`, or any template reference (`"asset:nav.<map>"`).
    #[serde(default)]
    pub tuning: BTreeMap<String, String>,
}

impl MapCfg {
    pub fn width(&self) -> usize {
        self.rows.iter().map(|r| r.chars().count()).max().unwrap_or(0)
    }
    pub fn height(&self) -> usize {
        self.rows.len()
    }
    /// The character at (x, row); `#` outside the rows.
    pub fn at(&self, x: usize, row: usize) -> char {
        self.rows.get(row).and_then(|r| r.chars().nth(x)).unwrap_or('#')
    }
    /// The walking cost of a character (`None`: blocked).
    pub fn cost(&self, c: char) -> Option<f32> {
        if let Some(t) = self.legend.get(&c.to_string()) {
            return t.walk.map(|w| w.max(1.0));
        }
        match c {
            '.' | 'S' | 'E' => Some(1.0),
            ',' => Some(2.0),
            _ => None,
        }
    }
    /// The world position of cell (x, row)'s center (XZ plane, the map centered on the origin).
    pub fn center(&self, x: usize, row: usize) -> [f32; 3] {
        let (w, h) = (self.width() as f32, self.height() as f32);
        [(x as f32 + 0.5 - 0.5 * w) * self.cell, 0.0, (row as f32 + 0.5 - 0.5 * h) * self.cell]
    }
    /// Cells whose character is `c`.
    pub fn cells_of(&self, c: char) -> Vec<(usize, usize)> {
        (0..self.height()).flat_map(|r| (0..self.width()).map(move |x| (x, r))).filter(|&(x, r)| self.at(x, r) == c).collect()
    }
    /// Cells whose legend entry has tag `tag`.
    pub fn tagged(&self, tag: &str) -> Vec<(usize, usize)> {
        let chars: Vec<char> =
            self.legend.iter().filter(|(_, t)| t.tag.as_deref() == Some(tag)).filter_map(|(k, _)| k.chars().next()).collect();
        (0..self.height()).flat_map(|r| (0..self.width()).map(move |x| (x, r))).filter(|&(x, r)| chars.contains(&self.at(x, r))).collect()
    }
}
