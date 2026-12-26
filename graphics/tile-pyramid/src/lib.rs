//! A big picture as a pyramid of tiles, browsed like a map.
//!
//! Level 0 is the picture at full size, cut into square tiles. Each level above
//! is the one below at half the size, until a level fits in a single tile. A
//! viewer draws the level whose pixels are no coarser than the screen's, and
//! only the tiles in view.
//!
//! Positions are in **canvas pixels**: the full-size picture, from its top
//! left. A layout file written against the picture is therefore in the same
//! units as the [`MapView`] over it.
//!
//! This crate holds only the arithmetic. Cutting the tiles and drawing them
//! belong to whoever has the pixels.

use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "tile-pyramid/1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Level {
    /// This level's picture, pixels.
    pub size: [u32; 2],
    pub cols: u32,
    pub rows: u32,
}

/// One tile: a level, then its column and row from the top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileId {
    pub level: u32,
    pub x: u32,
    pub y: u32,
}

/// A rectangle: left, top, width, height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pyramid {
    pub schema: String,
    /// The full picture, pixels.
    pub canvas: [u32; 2],
    /// A tile's side, pixels. Edge tiles may be smaller.
    pub tile: u32,
    /// Finest first: `levels[0]` is the canvas.
    pub levels: Vec<Level>,
}

impl Pyramid {
    /// The pyramid over a canvas, halving until one tile holds the picture.
    pub fn of(canvas: [u32; 2], tile: u32) -> Self {
        let tile = tile.max(1);
        let mut size = [canvas[0].max(1), canvas[1].max(1)];
        let mut levels = Vec::new();
        loop {
            let (cols, rows) = (size[0].div_ceil(tile), size[1].div_ceil(tile));
            levels.push(Level { size, cols, rows });
            if cols == 1 && rows == 1 {
                break;
            }
            size = [size[0].div_ceil(2), size[1].div_ceil(2)];
        }
        Self {
            schema: SCHEMA.to_owned(),
            canvas,
            tile,
            levels,
        }
    }

    pub fn coarsest(&self) -> u32 {
        self.levels.len() as u32 - 1
    }

    /// Where a tile's file lives, relative to the pyramid's own file.
    pub fn path(&self, id: TileId) -> String {
        format!("tiles/{}/{}-{}.png", id.level, id.x, id.y)
    }

    /// A tile's own pixels within its level's picture.
    pub fn cut(&self, id: TileId) -> Option<[u32; 4]> {
        let level = self.levels.get(id.level as usize)?;
        if id.x >= level.cols || id.y >= level.rows {
            return None;
        }
        let (x, y) = (id.x * self.tile, id.y * self.tile);
        Some([
            x,
            y,
            self.tile.min(level.size[0] - x),
            self.tile.min(level.size[1] - y),
        ])
    }

    /// The part of the canvas a tile covers.
    pub fn covers(&self, id: TileId) -> Option<Rect> {
        let [x, y, w, h] = self.cut(id)?;
        let level = self.levels[id.level as usize];
        // A level's size is rounded up, so scale by the true ratio, not 2^k:
        // the last tile then ends exactly on the canvas's edge.
        let sx = self.canvas[0] as f32 / level.size[0] as f32;
        let sy = self.canvas[1] as f32 / level.size[1] as f32;
        Some(Rect {
            x: x as f32 * sx,
            y: y as f32 * sy,
            w: w as f32 * sx,
            h: h as f32 * sy,
        })
    }

    /// The coarsest level still at least as fine as the screen, at `zoom`
    /// screen pixels to a canvas pixel.
    pub fn level_for(&self, zoom: f32) -> u32 {
        if zoom <= 0.0 || zoom >= 1.0 {
            return 0;
        }
        ((1.0 / zoom).log2().floor() as u32).min(self.coarsest())
    }

    /// The tiles of a level that touch a rectangle of the canvas, row by row.
    pub fn visible(&self, level: u32, view: Rect) -> Vec<TileId> {
        let Some(l) = self.levels.get(level as usize) else {
            return Vec::new();
        };
        let step = [
            self.tile as f32 * self.canvas[0] as f32 / l.size[0] as f32,
            self.tile as f32 * self.canvas[1] as f32 / l.size[1] as f32,
        ];
        let span = |low: f32, high: f32, step: f32, count: u32| {
            if high <= 0.0 || low >= step * count as f32 || high <= low {
                return 0..0;
            }
            let first = (low / step).floor().max(0.0) as u32;
            let last = ((high / step).ceil() as u32).min(count);
            first..last
        };
        let xs = span(view.x, view.x + view.w, step[0], l.cols);
        let ys = span(view.y, view.y + view.h, step[1], l.rows);
        ys.flat_map(|y| xs.clone().map(move |x| TileId { level, x, y }))
            .collect()
    }

    /// Every tile there is, finest level first.
    pub fn tiles(&self) -> Vec<TileId> {
        let mut out = Vec::new();
        for (level, l) in self.levels.iter().enumerate() {
            for y in 0..l.rows {
                for x in 0..l.cols {
                    out.push(TileId {
                        level: level as u32,
                        x,
                        y,
                    });
                }
            }
        }
        out
    }
}

/// A pan-and-zoom view of a canvas: the canvas point in the middle of the
/// screen, and how many screen pixels a canvas pixel takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapView {
    pub centre: [f32; 2],
    pub zoom: f32,
}

impl MapView {
    /// The zoom at which the whole canvas just fits on the screen.
    pub fn contain(canvas: [u32; 2], screen: [f32; 2]) -> f32 {
        (screen[0] / canvas[0] as f32).min(screen[1] / canvas[1] as f32)
    }

    /// The zoom at which the canvas just covers the screen.
    pub fn cover(canvas: [u32; 2], screen: [f32; 2]) -> f32 {
        (screen[0] / canvas[0] as f32).max(screen[1] / canvas[1] as f32)
    }

    /// The whole canvas, centred.
    pub fn whole(canvas: [u32; 2], screen: [f32; 2]) -> Self {
        Self {
            centre: [canvas[0] as f32 * 0.5, canvas[1] as f32 * 0.5],
            zoom: Self::contain(canvas, screen),
        }
    }

    pub fn to_screen(&self, p: [f32; 2], screen: [f32; 2]) -> [f32; 2] {
        [
            screen[0] * 0.5 + (p[0] - self.centre[0]) * self.zoom,
            screen[1] * 0.5 + (p[1] - self.centre[1]) * self.zoom,
        ]
    }

    pub fn to_canvas(&self, s: [f32; 2], screen: [f32; 2]) -> [f32; 2] {
        [
            self.centre[0] + (s[0] - screen[0] * 0.5) / self.zoom,
            self.centre[1] + (s[1] - screen[1] * 0.5) / self.zoom,
        ]
    }

    /// Move the view so a canvas point sits under a screen point: what a drag
    /// does with the point first taken hold of.
    pub fn pin(&mut self, canvas_point: [f32; 2], screen_point: [f32; 2], screen: [f32; 2]) {
        self.centre = [
            canvas_point[0] - (screen_point[0] - screen[0] * 0.5) / self.zoom,
            canvas_point[1] - (screen_point[1] - screen[1] * 0.5) / self.zoom,
        ];
    }

    /// Change the zoom, keeping whatever is under a screen point under it.
    pub fn zoom_about(&mut self, screen_point: [f32; 2], zoom: f32, screen: [f32; 2]) {
        let held = self.to_canvas(screen_point, screen);
        self.zoom = zoom;
        self.pin(held, screen_point, screen);
    }

    /// The part of the canvas plane the screen shows. It may reach past the
    /// canvas's edges.
    pub fn shows(&self, screen: [f32; 2]) -> Rect {
        let (w, h) = (screen[0] / self.zoom, screen[1] / self.zoom);
        Rect {
            x: self.centre[0] - w * 0.5,
            y: self.centre[1] - h * 0.5,
            w,
            h,
        }
    }

    /// Hold the zoom to `range`, and the view to the canvas: along an axis
    /// where the canvas is smaller than the screen it is centred, and
    /// otherwise the screen never shows past its edge.
    pub fn clamp(&mut self, canvas: [u32; 2], screen: [f32; 2], range: [f32; 2]) {
        self.zoom = self.zoom.clamp(range[0], range[1]);
        for k in 0..2 {
            let size = canvas[k] as f32;
            let half = screen[k] * 0.5 / self.zoom;
            self.centre[k] = if half * 2.0 >= size {
                size * 0.5
            } else {
                self.centre[k].clamp(half, size - half)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLATE: [u32; 2] = [1440, 2960];

    #[test]
    fn a_pyramid_halves_until_one_tile_holds_it() {
        let p = Pyramid::of(PLATE, 512);
        let sizes: Vec<[u32; 2]> = p.levels.iter().map(|l| l.size).collect();
        assert_eq!(sizes, [[1440, 2960], [720, 1480], [360, 740], [180, 370]]);
        let grids: Vec<(u32, u32)> = p.levels.iter().map(|l| (l.cols, l.rows)).collect();
        assert_eq!(grids, [(3, 6), (2, 3), (1, 2), (1, 1)]);
        assert_eq!(p.coarsest(), 3);
        assert_eq!(p.tiles().len(), 18 + 6 + 2 + 1);
    }

    #[test]
    fn a_picture_smaller_than_a_tile_is_one_level() {
        let p = Pyramid::of([300, 200], 512);
        assert_eq!(p.levels.len(), 1);
        assert_eq!(
            p.cut(TileId {
                level: 0,
                x: 0,
                y: 0
            }),
            Some([0, 0, 300, 200])
        );
    }

    #[test]
    fn edge_tiles_are_cut_short_and_none_lie_outside() {
        let p = Pyramid::of(PLATE, 512);
        assert_eq!(
            p.cut(TileId {
                level: 0,
                x: 2,
                y: 5
            }),
            Some([1024, 2560, 416, 400])
        );
        assert_eq!(
            p.cut(TileId {
                level: 0,
                x: 3,
                y: 0
            }),
            None
        );
        assert_eq!(
            p.cut(TileId {
                level: 9,
                x: 0,
                y: 0
            }),
            None
        );
    }

    #[test]
    fn every_levels_tiles_cover_the_canvas_exactly_once() {
        // An odd size, so the halving rounds at every level.
        let p = Pyramid::of([1441, 2963], 256);
        for level in 0..=p.coarsest() {
            let l = p.levels[level as usize];
            let mut area = 0.0;
            for y in 0..l.rows {
                for x in 0..l.cols {
                    let r = p.covers(TileId { level, x, y }).expect("a tile");
                    area += r.w * r.h;
                    assert!(r.x + r.w <= 1441.01 && r.y + r.h <= 2963.01, "{r:?}");
                }
            }
            let whole = 1441.0 * 2963.0;
            assert!((area - whole).abs() / whole < 1e-4, "level {level}: {area}");
        }
    }

    #[test]
    fn the_level_is_the_coarsest_still_as_fine_as_the_screen() {
        let p = Pyramid::of(PLATE, 512);
        assert_eq!(p.level_for(2.0), 0);
        assert_eq!(p.level_for(1.0), 0);
        assert_eq!(p.level_for(0.6), 0);
        assert_eq!(p.level_for(0.5), 1);
        assert_eq!(p.level_for(0.26), 1);
        assert_eq!(p.level_for(0.25), 2);
        assert_eq!(p.level_for(0.01), 3);
    }

    #[test]
    fn only_the_tiles_in_view_are_asked_for() {
        let p = Pyramid::of(PLATE, 512);
        let view = Rect {
            x: 500.0,
            y: 500.0,
            w: 100.0,
            h: 600.0,
        };
        let ids = p.visible(0, view);
        assert_eq!(
            ids,
            [
                TileId {
                    level: 0,
                    x: 0,
                    y: 0
                },
                TileId {
                    level: 0,
                    x: 1,
                    y: 0
                },
                TileId {
                    level: 0,
                    x: 0,
                    y: 1
                },
                TileId {
                    level: 0,
                    x: 1,
                    y: 1
                },
                TileId {
                    level: 0,
                    x: 0,
                    y: 2
                },
                TileId {
                    level: 0,
                    x: 1,
                    y: 2
                },
            ]
        );
        // A view wider than the canvas asks for the whole level and no more.
        let wide = Rect {
            x: -5000.0,
            y: -5000.0,
            w: 20000.0,
            h: 20000.0,
        };
        assert_eq!(p.visible(1, wide).len(), 6);
        let off = Rect {
            x: 2000.0,
            y: 0.0,
            w: 300.0,
            h: 300.0,
        };
        assert!(p.visible(0, off).is_empty());
    }

    #[test]
    fn a_drag_keeps_the_held_point_under_the_finger() {
        let screen = [800.0, 600.0];
        let mut view = MapView {
            centre: [700.0, 1400.0],
            zoom: 0.5,
        };
        let held = view.to_canvas([200.0, 150.0], screen);
        view.pin(held, [420.0, 333.0], screen);
        let now = view.to_screen(held, screen);
        assert!((now[0] - 420.0).abs() < 1e-3 && (now[1] - 333.0).abs() < 1e-3);
    }

    #[test]
    fn a_zoom_keeps_what_is_under_the_pointer() {
        let screen = [800.0, 600.0];
        let mut view = MapView {
            centre: [700.0, 1400.0],
            zoom: 0.5,
        };
        let under = view.to_canvas([650.0, 100.0], screen);
        view.zoom_about([650.0, 100.0], 1.7, screen);
        let after = view.to_canvas([650.0, 100.0], screen);
        assert_eq!(view.zoom, 1.7);
        assert!((under[0] - after[0]).abs() < 1e-2 && (under[1] - after[1]).abs() < 1e-2);
    }

    #[test]
    fn the_whole_canvas_fits_and_is_centred() {
        let screen = [1600.0, 900.0];
        let view = MapView::whole(PLATE, screen);
        assert!((view.zoom - 900.0 / 2960.0).abs() < 1e-6);
        let shows = view.shows(screen);
        assert!(shows.y.abs() < 1e-2 && (shows.h - 2960.0).abs() < 1e-2);
        assert!(shows.x < 0.0);
    }

    #[test]
    fn the_view_never_shows_past_an_edge_it_can_reach() {
        let screen = [400.0, 800.0];
        let range = [0.1, 2.0];
        let mut view = MapView {
            centre: [-900.0, 9000.0],
            zoom: 1.0,
        };
        view.clamp(PLATE, screen, range);
        let shows = view.shows(screen);
        assert!(shows.x >= -1e-3 && shows.y + shows.h <= 2960.0 + 1e-3);
        // Zoomed far out, the canvas is smaller than the screen: centred.
        let mut far = MapView {
            centre: [0.0, 0.0],
            zoom: 0.001,
        };
        far.clamp(PLATE, screen, range);
        assert_eq!(far.zoom, 0.1);
        assert_eq!(far.centre, [720.0, 1480.0]);
    }
}
