//! Where the scene sits in the webview, and window ↔ scene coordinates.
//!
//! The host page letterboxes the 1920×1080 scene inside the webview with
//! [`fit`]; the window uses the same function to map pointer positions to
//! scene pixels, so a mark drawn in the page lands where the pointer was.

use serde::{Deserialize, Serialize};

pub const SCENE_W: f64 = 1920.0;
pub const SCENE_H: f64 = 1080.0;

/// Space kept around the scene inside the webview, in points, so the
/// frame's edge stays visible against the stage.
pub const PAD: f64 = 16.0;

/// A drag shorter than this (in scene pixels) on both axes marks a point.
pub const POINT_DRAG: f64 = 8.0;

/// The contain-fit of the scene in a `w`×`h` view: scale `k` and the
/// offset of the scene's top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub k: f64,
    pub ox: f64,
    pub oy: f64,
}

pub fn fit(w: f64, h: f64, pad: f64) -> Fit {
    let k = ((w - 2.0 * pad) / SCENE_W)
        .min((h - 2.0 * pad) / SCENE_H)
        .max(0.0);
    Fit {
        k,
        ox: (w - SCENE_W * k) / 2.0,
        oy: (h - SCENE_H * k) / 2.0,
    }
}

/// A zoom other than fit: scale `k` (1 is one scene pixel per point) and
/// the scene point `(cx, cy)` at the view's centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    pub k: f64,
    pub cx: f64,
    pub cy: f64,
}

impl Zoom {
    /// Scale `k` with scene point `s` under view point `v` of a `w`×`h` view.
    pub fn anchored(k: f64, s: (f64, f64), v: (f64, f64), w: f64, h: f64) -> Zoom {
        Zoom {
            k,
            cx: s.0 + (w / 2.0 - v.0) / k,
            cy: s.1 + (h / 2.0 - v.1) / k,
        }
    }

    /// The same zoom with its centre moved to where [`place`] puts it, so
    /// panning past an edge doesn't build up slack.
    pub fn clamped(self, w: f64, h: f64, pad: f64) -> Zoom {
        let f = place(w, h, pad, Some(self));
        Zoom {
            k: self.k,
            cx: (w / 2.0 - f.ox) / self.k,
            cy: (h / 2.0 - f.oy) / self.k,
        }
    }
}

/// Where the scene sits in a `w`×`h` view: fit, or zoomed. A zoomed axis
/// the view can hold is centred; a larger one keeps `pad` of stage at most
/// past either edge.
pub fn place(w: f64, h: f64, pad: f64, zoom: Option<Zoom>) -> Fit {
    let Some(z) = zoom else {
        return fit(w, h, pad);
    };
    let axis = |view: f64, size: f64, c: f64| {
        let s = size * z.k;
        if s + 2.0 * pad <= view {
            (view - s) / 2.0
        } else {
            (view / 2.0 - c * z.k).clamp(view - s - pad, pad)
        }
    };
    Fit {
        k: z.k,
        ox: axis(w, SCENE_W, z.cx),
        oy: axis(h, SCENE_H, z.cy),
    }
}

/// A view's rectangle, in window points, and the zoom it shows the scene at.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub zoom: Option<Zoom>,
}

impl ViewRect {
    pub fn fit(&self) -> Fit {
        place(self.w, self.h, PAD, self.zoom)
    }

    /// A window point in scene pixels, clamped to the frame and rounded.
    pub fn to_scene(&self, px: f64, py: f64) -> (f64, f64) {
        let f = self.fit();
        if f.k <= 0.0 {
            return (0.0, 0.0);
        }
        let x = (px - self.x - f.ox) / f.k;
        let y = (py - self.y - f.oy) / f.k;
        (x.clamp(0.0, SCENE_W).round(), y.clamp(0.0, SCENE_H).round())
    }

    /// Whether a window point is over the scene itself (not the letterbox).
    pub fn contains_scene_point(&self, px: f64, py: f64) -> bool {
        let f = self.fit();
        let x = px - self.x - f.ox;
        let y = py - self.y - f.oy;
        f.k > 0.0 && x >= 0.0 && y >= 0.0 && x <= SCENE_W * f.k && y <= SCENE_H * f.k
    }

    /// A scene rectangle in window points: `(x, y, w, h)`.
    pub fn from_scene(&self, r: &Region) -> (f64, f64, f64, f64) {
        let f = self.fit();
        let (x, y, w, h) = r.xywh();
        (
            self.x + f.ox + x * f.k,
            self.y + f.oy + y * f.k,
            w * f.k,
            h * f.k,
        )
    }
}

/// What an annotation points at, in the scene's 1920×1080 frame.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Region {
    Point { x: f64, y: f64 },
    Rect { x: f64, y: f64, w: f64, h: f64 },
}

impl Region {
    /// The region a drag between two scene points makes: a rectangle, or
    /// the starting point when the drag was too short to mean one.
    pub fn from_drag(a: (f64, f64), b: (f64, f64)) -> Self {
        let w = (a.0 - b.0).abs();
        let h = (a.1 - b.1).abs();
        if w < POINT_DRAG && h < POINT_DRAG {
            Region::Point { x: a.0, y: a.1 }
        } else {
            Region::Rect {
                x: a.0.min(b.0),
                y: a.1.min(b.1),
                w,
                h,
            }
        }
    }

    /// `(x, y, w, h)`, with a point as a zero-size rectangle (the shape the
    /// scene's `inspect(rect)` and the page's marks take).
    pub fn xywh(&self) -> (f64, f64, f64, f64) {
        match *self {
            Region::Point { x, y } => (x, y, 0.0, 0.0),
            Region::Rect { x, y, w, h } => (x, y, w, h),
        }
    }

    pub fn to_json(self) -> serde_json::Value {
        let (x, y, w, h) = self.xywh();
        serde_json::json!({ "x": x, "y": y, "w": w, "h": h })
    }
}

/// The smallest whole-point rectangle covering `(x, y, w, h)`. WebKit sizes
/// its content in whole points, so a fractional frame would leave a sliver
/// of the slot uncovered.
pub fn snap_out(x: f64, y: f64, w: f64, h: f64) -> (f64, f64, f64, f64) {
    let x0 = x.floor();
    let y0 = y.floor();
    let x1 = (x + w).ceil();
    let y1 = (y + h).ceil();
    (x0, y0, x1 - x0, y1 - y0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_letterboxes_inside_the_padding() {
        // Wider than 16:9: bars left and right.
        let f = fit(2000.0, 1000.0, 16.0);
        assert!((f.k - (1000.0 - 32.0) / 1080.0).abs() < 1e-12);
        assert!((f.oy - 16.0).abs() < 1e-9);
        assert!((f.ox - (2000.0 - 1920.0 * f.k) / 2.0).abs() < 1e-9);
        // Taller: bars top and bottom.
        let f = fit(1000.0, 1000.0, 16.0);
        assert!((f.ox - 16.0).abs() < 1e-9);
        assert!(f.oy > 16.0);
        // Too small for the padding: nothing to show, no negative scale.
        assert_eq!(fit(20.0, 20.0, 16.0).k, 0.0);
    }

    #[test]
    fn a_zoom_keeps_its_anchor_under_the_pointer() {
        let (w, h) = (1000.0, 600.0);
        let z = Zoom::anchored(1.0, (960.0, 540.0), (300.0, 200.0), w, h);
        let f = place(w, h, 16.0, Some(z));
        assert!((f.ox + 960.0 - 300.0).abs() < 1e-9);
        assert!((f.oy + 540.0 - 200.0).abs() < 1e-9);
    }

    #[test]
    fn a_zoom_stops_at_the_scene_edges() {
        let (w, h) = (1000.0, 600.0);
        // Centred on the top-left corner: the corner sits `pad` in.
        let f = place(w, h, 16.0, Some(Zoom { k: 1.0, cx: 0.0, cy: 0.0 }));
        assert_eq!((f.ox, f.oy), (16.0, 16.0));
        // Far past the bottom-right corner: that corner sits `pad` in.
        let z = Zoom { k: 1.0, cx: 5000.0, cy: 5000.0 };
        let f = place(w, h, 16.0, Some(z));
        assert_eq!((f.ox, f.oy), (w - 1920.0 - 16.0, h - 1080.0 - 16.0));
        // Clamping moves the centre to the edge, so panning back is immediate.
        let c = z.clamped(w, h, 16.0);
        assert_eq!(place(w, h, 16.0, Some(c)), f);
        assert!((c.cx - (1920.0 + 16.0 - w / 2.0)).abs() < 1e-9);
        // An axis the view holds is centred.
        let f = place(3000.0, 600.0, 16.0, Some(Zoom { k: 1.0, cx: 0.0, cy: 540.0 }));
        assert_eq!(f.ox, (3000.0 - 1920.0) / 2.0);
    }

    #[test]
    fn window_points_map_to_scene_pixels_and_back() {
        let v = ViewRect {
            x: 10.0,
            y: 40.0,
            w: 992.0,
            h: 572.0,
            zoom: None,
        };
        let f = v.fit();
        // The scene's corners.
        assert_eq!(v.to_scene(10.0 + f.ox, 40.0 + f.oy), (0.0, 0.0));
        assert_eq!(
            v.to_scene(10.0 + f.ox + 1920.0 * f.k, 40.0 + f.oy + 1080.0 * f.k),
            (1920.0, 1080.0)
        );
        // Outside the frame clamps to its edge.
        assert_eq!(v.to_scene(0.0, 0.0), (0.0, 0.0));
        assert_eq!(v.to_scene(5000.0, 5000.0), (1920.0, 1080.0));
        // Round trip of a rectangle.
        let r = Region::Rect {
            x: 100.0,
            y: 200.0,
            w: 300.0,
            h: 150.0,
        };
        let (wx, wy, ww, wh) = v.from_scene(&r);
        assert_eq!(v.to_scene(wx, wy), (100.0, 200.0));
        assert_eq!(v.to_scene(wx + ww, wy + wh), (400.0, 350.0));
        assert!(v.contains_scene_point(wx, wy));
        assert!(!v.contains_scene_point(10.0 + f.ox - 1.0, 300.0));
    }

    #[test]
    fn short_drags_are_points() {
        assert_eq!(
            Region::from_drag((50.0, 60.0), (55.0, 63.0)),
            Region::Point { x: 50.0, y: 60.0 }
        );
        assert_eq!(
            Region::from_drag((300.0, 200.0), (100.0, 205.0)),
            Region::Rect {
                x: 100.0,
                y: 200.0,
                w: 200.0,
                h: 5.0
            }
        );
        assert_eq!(
            Region::Point { x: 1.0, y: 2.0 }.to_json(),
            serde_json::json!({"x": 1.0, "y": 2.0, "w": 0.0, "h": 0.0})
        );
    }

    #[test]
    fn snapping_covers_the_slot() {
        assert_eq!(
            snap_out(10.5, 20.25, 756.5, 400.0),
            (10.0, 20.0, 757.0, 401.0)
        );
        assert_eq!(snap_out(1.0, 2.0, 3.0, 4.0), (1.0, 2.0, 3.0, 4.0));
    }
}
