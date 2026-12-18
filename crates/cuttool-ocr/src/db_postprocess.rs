//! Pure-Rust DBNet (`DBPostProcess`) probability-map post-processing.
//!
//! Converts the `[1, 1, H, W]` sigmoid probability map emitted by PP-OCRv5 DET into
//! unclipped, clockwise-ordered text quads in natural reading order — with zero C++
//! dependencies (no `clipper-sys`).

use image::{GrayImage, Luma};
use imageproc::contours::{find_contours, BorderType};

/// Hyperparameters for DBNet probability-map box extraction.
#[derive(Debug, Clone, Copy)]
pub struct DbPostProcessConfig {
    /// Pixel probability binarization threshold (`0.3` in official PaddleOCR).
    pub thresh: f32,
    /// Minimum mean probability inside a candidate box (`0.6` in official PaddleOCR).
    pub box_thresh: f32,
    /// Outward polygon unclip expansion factor (`1.5` in official PaddleOCR).
    pub unclip_ratio: f32,
    /// Maximum contour candidates evaluated per image (`1000` in official PaddleOCR).
    pub max_candidates: usize,
    /// Minimum box short-side length in pixels (`3.0`).
    pub min_size: f32,
}

impl Default for DbPostProcessConfig {
    fn default() -> Self {
        Self {
            thresh: 0.3,
            box_thresh: 0.6,
            unclip_ratio: 1.5,
            max_candidates: 1000,
            min_size: 3.0,
        }
    }
}

/// Detected text quad in target (preprocessed) image coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectedBox {
    /// Four corners `[[x0, y0], [x1, y1], [x2, y2], [x3, y3]]` clockwise from top-left.
    pub polygon: [[f32; 2]; 4],
    /// Mean DBNet probability inside the shrunk candidate region.
    pub score: f32,
}

impl DetectedBox {
    /// Axis-aligned bounding box `[min_x, min_y, max_x, max_y]`.
    pub fn aabb(&self) -> [f32; 4] {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for pt in &self.polygon {
            min_x = min_x.min(pt[0]);
            min_y = min_y.min(pt[1]);
            max_x = max_x.max(pt[0]);
            max_y = max_y.max(pt[1]);
        }
        [min_x, min_y, max_x, max_y]
    }
}

/// Oriented bounding box (OBB) representation computed via rotating calipers.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Obb {
    pub center: [f64; 2],
    pub axis_u: [f64; 2],
    pub axis_v: [f64; 2],
    pub half_u: f64,
    pub half_v: f64,
    pub width: f64,
    pub height: f64,
}

impl Obb {
    /// Computes the four corners of this OBB with an outward normal expansion of `expand` pixels.
    pub fn corners_expanded(&self, expand: f64) -> [[f64; 2]; 4] {
        let hu = self.half_u + expand;
        let hv = self.half_v + expand;
        let ux = self.axis_u[0] * hu;
        let uy = self.axis_u[1] * hu;
        let vx = self.axis_v[0] * hv;
        let vy = self.axis_v[1] * hv;
        let cx = self.center[0];
        let cy = self.center[1];
        [
            [cx - ux - vx, cy - uy - vy],
            [cx + ux - vx, cy + uy - vy],
            [cx + ux + vx, cy + uy + vy],
            [cx - ux + vx, cy - uy + vy],
        ]
    }
}

/// Extracts text boxes from a flattened row-major `[map_h, map_w]` probability map (`[0, 1]`).
///
/// Coordinates are scaled by `(scale_x, scale_y)` and clamped to `[0..clamp_w, 0..clamp_h]`,
/// then sorted into natural top-to-bottom, left-to-right reading order.
#[allow(clippy::too_many_arguments)]
pub fn extract_boxes(
    prob_map: &[f32],
    map_w: usize,
    map_h: usize,
    scale_x: f32,
    scale_y: f32,
    clamp_w: f32,
    clamp_h: f32,
    cfg: &DbPostProcessConfig,
) -> Vec<DetectedBox> {
    if map_w == 0 || map_h == 0 || prob_map.len() < map_w.saturating_mul(map_h) {
        return Vec::new();
    }

    // Pad binary mask with a 1-pixel zero border so contours touching image edges
    // always produce clean `BorderType::Outer` boundaries in `imageproc::contours`.
    let pad_w = (map_w + 2) as u32;
    let pad_h = (map_h + 2) as u32;
    let mut binary = GrayImage::from_pixel(pad_w, pad_h, Luma([0u8]));
    let raw = binary.as_mut();
    let stride = pad_w as usize;

    for y in 0..map_h {
        let src_row = &prob_map[y * map_w..(y + 1) * map_w];
        let dst_row = &mut raw[(y + 1) * stride + 1..(y + 1) * stride + 1 + map_w];
        for (dst_px, &p) in dst_row.iter_mut().zip(src_row.iter()) {
            if p > cfg.thresh {
                *dst_px = 255;
            }
        }
    }

    let contours = find_contours::<i32>(&binary);
    let mut outer_indices: Vec<usize> = contours
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            if c.border_type == BorderType::Outer && c.points.len() >= 3 {
                Some(idx)
            } else {
                None
            }
        })
        .collect();

    if outer_indices.len() > cfg.max_candidates {
        outer_indices
            .sort_unstable_by(|&a, &b| contours[b].points.len().cmp(&contours[a].points.len()));
        outer_indices.truncate(cfg.max_candidates);
    }

    let mut boxes = Vec::with_capacity(outer_indices.len().min(64));

    for idx in outer_indices {
        let contour = &contours[idx];
        let pts: Vec<[f64; 2]> = contour
            .points
            .iter()
            .map(|p| [(p.x - 1) as f64, (p.y - 1) as f64])
            .collect();

        let hull = convex_hull(&pts);
        if hull.len() < 3 {
            continue;
        }

        let Some(obb) = min_area_obb(&hull) else {
            continue;
        };

        if obb.width.min(obb.height) < cfg.min_size as f64 {
            continue;
        }

        let score = mean_score_in_obb(prob_map, map_w, map_h, &obb);
        if score < cfg.box_thresh {
            continue;
        }

        // Exact DBNet outward unclip distance: `area * unclip_ratio / perimeter`.
        let area = obb.width * obb.height;
        let perimeter = 2.0 * (obb.width + obb.height);
        let unclip_dist = if perimeter > 1e-6 {
            area * (cfg.unclip_ratio as f64) / perimeter
        } else {
            0.0
        };

        let expanded = order_points_clockwise(obb.corners_expanded(unclip_dist));
        let mut poly = [[0.0_f32; 2]; 4];
        for (i, pt) in expanded.iter().enumerate() {
            poly[i][0] = ((pt[0] as f32) * scale_x).clamp(0.0, clamp_w);
            poly[i][1] = ((pt[1] as f32) * scale_y).clamp(0.0, clamp_h);
        }

        let top_w = dist_f32(poly[0], poly[1]);
        let bot_w = dist_f32(poly[3], poly[2]);
        let left_h = dist_f32(poly[0], poly[3]);
        let right_h = dist_f32(poly[1], poly[2]);
        if top_w.max(bot_w) < cfg.min_size || left_h.max(right_h) < cfg.min_size {
            continue;
        }

        boxes.push(DetectedBox {
            polygon: poly,
            score,
        });
    }

    sort_boxes_reading_order(&mut boxes);
    boxes
}

/// Andrew's monotone chain convex hull in O(n log n), robust to collinear/duplicate points.
pub(crate) fn convex_hull(points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    if points.len() < 3 {
        return points.to_vec();
    }

    let mut pts = points.to_vec();
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    pts.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9);
    if pts.len() < 3 {
        return pts;
    }

    let cross = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| -> f64 {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    };

    let mut lower: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }

    let mut upper: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }

    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Computes the minimum-area oriented bounding box enclosing a convex hull.
pub(crate) fn min_area_obb(hull: &[[f64; 2]]) -> Option<Obb> {
    let n = hull.len();
    if n < 3 {
        return None;
    }

    let mut best_area = f64::INFINITY;
    let mut best_obb: Option<Obb> = None;

    for i in 0..n {
        let a = hull[i];
        let b = hull[(i + 1) % n];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let edge_len = (dx * dx + dy * dy).sqrt();
        if edge_len < 1e-9 {
            continue;
        }
        let ux = dx / edge_len;
        let uy = dy / edge_len;
        let vx = -uy;
        let vy = ux;

        let mut min_u = f64::INFINITY;
        let mut max_u = f64::NEG_INFINITY;
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;

        for &p in hull {
            let pu = p[0] * ux + p[1] * uy;
            let pv = p[0] * vx + p[1] * vy;
            if pu < min_u {
                min_u = pu;
            }
            if pu > max_u {
                max_u = pu;
            }
            if pv < min_v {
                min_v = pv;
            }
            if pv > max_v {
                max_v = pv;
            }
        }

        let width = max_u - min_u;
        let height = max_v - min_v;
        let area = width * height;
        if area < best_area {
            best_area = area;
            let cu = 0.5 * (min_u + max_u);
            let cv = 0.5 * (min_v + max_v);
            let cx = cu * ux + cv * vx;
            let cy = cu * uy + cv * vy;
            best_obb = Some(Obb {
                center: [cx, cy],
                axis_u: [ux, uy],
                axis_v: [vx, vy],
                half_u: 0.5 * width,
                half_v: 0.5 * height,
                width,
                height,
            });
        }
    }

    best_obb
}

/// Computes the mean probability of all map pixels inside the candidate OBB.
fn mean_score_in_obb(prob_map: &[f32], map_w: usize, map_h: usize, obb: &Obb) -> f32 {
    let corners = obb.corners_expanded(0.0);
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for c in &corners {
        min_x = min_x.min(c[0]);
        min_y = min_y.min(c[1]);
        max_x = max_x.max(c[0]);
        max_y = max_y.max(c[1]);
    }

    let x0 = (min_x.floor() as isize).clamp(0, map_w as isize - 1) as usize;
    let x1 = (max_x.ceil() as isize).clamp(0, map_w as isize - 1) as usize;
    let y0 = (min_y.floor() as isize).clamp(0, map_h as isize - 1) as usize;
    let y1 = (max_y.ceil() as isize).clamp(0, map_h as isize - 1) as usize;

    let mut sum = 0.0_f64;
    let mut count = 0usize;
    let mut aabb_sum = 0.0_f64;
    let mut aabb_count = 0usize;

    let lim_u = obb.half_u + 0.5;
    let lim_v = obb.half_v + 0.5;

    for y in y0..=y1 {
        let dy = y as f64 - obb.center[1];
        let row = &prob_map[y * map_w..(y + 1) * map_w];
        for x in x0..=x1 {
            let p = row[x] as f64;
            aabb_sum += p;
            aabb_count += 1;

            let dx = x as f64 - obb.center[0];
            let proj_u = (dx * obb.axis_u[0] + dy * obb.axis_u[1]).abs();
            let proj_v = (dx * obb.axis_v[0] + dy * obb.axis_v[1]).abs();
            if proj_u <= lim_u && proj_v <= lim_v {
                sum += p;
                count += 1;
            }
        }
    }

    if count > 0 {
        (sum / count as f64) as f32
    } else if aabb_count > 0 {
        (aabb_sum / aabb_count as f64) as f32
    } else {
        0.0
    }
}

/// Orders 4 quad corners clockwise starting from the top-left corner (`[TL, TR, BR, BL]`)
/// in screen coordinates (X right, Y down).
pub(crate) fn order_points_clockwise(pts: [[f64; 2]; 4]) -> [[f64; 2]; 4] {
    let cx = 0.25 * (pts[0][0] + pts[1][0] + pts[2][0] + pts[3][0]);
    let cy = 0.25 * (pts[0][1] + pts[1][1] + pts[2][1] + pts[3][1]);

    // In Y-down coordinates, increasing `atan2(y - cy, x - cx)` sweeps clockwise:
    // TL (~ -3pi/4) -> TR (~ -pi/4) -> BR (~ +pi/4) -> BL (~ +3pi/4).
    let mut ordered = pts;
    ordered.sort_by(|a, b| {
        let ang_a = (a[1] - cy).atan2(a[0] - cx);
        let ang_b = (b[1] - cy).atan2(b[0] - cx);
        ang_a.total_cmp(&ang_b)
    });

    // Rotate so the corner with minimal (x + y) is index 0 (top-left).
    let mut tl_idx = 0usize;
    let mut best_sum = f64::INFINITY;
    for (i, pt) in ordered.iter().enumerate() {
        let s = pt[0] + pt[1];
        if s < best_sum {
            best_sum = s;
            tl_idx = i;
        }
    }

    [
        ordered[tl_idx],
        ordered[(tl_idx + 1) % 4],
        ordered[(tl_idx + 2) % 4],
        ordered[(tl_idx + 3) % 4],
    ]
}

/// Sorts detected text boxes into natural reading order: clusters boxes with overlapping
/// vertical spans into visual rows, sorts rows top-to-bottom, and boxes left-to-right.
pub fn sort_boxes_reading_order(boxes: &mut Vec<DetectedBox>) {
    if boxes.len() <= 1 {
        return;
    }

    // Initial pass: sort by vertical center ascending, breaking ties by left X ascending.
    let mut indexed: Vec<(usize, [f32; 4])> = boxes
        .iter()
        .enumerate()
        .map(|(i, b)| (i, b.aabb()))
        .collect();

    indexed.sort_by(|(_, a), (_, b)| {
        let cy_a = 0.5 * (a[1] + a[3]);
        let cy_b = 0.5 * (b[1] + b[3]);
        cy_a.total_cmp(&cy_b).then_with(|| a[0].total_cmp(&b[0]))
    });

    struct RowCluster {
        indices: Vec<(usize, [f32; 4])>,
        y_min_sum: f32,
        y_max_sum: f32,
        cy_sum: f32,
    }

    impl RowCluster {
        fn new(idx: usize, aabb: [f32; 4]) -> Self {
            Self {
                indices: vec![(idx, aabb)],
                y_min_sum: aabb[1],
                y_max_sum: aabb[3],
                cy_sum: 0.5 * (aabb[1] + aabb[3]),
            }
        }

        fn mean_y_min(&self) -> f32 {
            self.y_min_sum / self.indices.len() as f32
        }

        fn mean_y_max(&self) -> f32 {
            self.y_max_sum / self.indices.len() as f32
        }

        fn mean_cy(&self) -> f32 {
            self.cy_sum / self.indices.len() as f32
        }

        fn matches(&self, aabb: [f32; 4]) -> bool {
            let row_y0 = self.mean_y_min();
            let row_y1 = self.mean_y_max();
            let row_h = (row_y1 - row_y0).max(1.0);
            let box_h = (aabb[3] - aabb[1]).max(1.0);
            let min_h = row_h.min(box_h);

            let overlap = row_y1.min(aabb[3]) - row_y0.max(aabb[1]);
            let box_cy = 0.5 * (aabb[1] + aabb[3]);
            let cy_dist = (box_cy - self.mean_cy()).abs();

            overlap >= 0.4 * min_h || cy_dist <= 0.45 * min_h
        }

        fn push(&mut self, idx: usize, aabb: [f32; 4]) {
            self.indices.push((idx, aabb));
            self.y_min_sum += aabb[1];
            self.y_max_sum += aabb[3];
            self.cy_sum += 0.5 * (aabb[1] + aabb[3]);
        }
    }

    let mut rows: Vec<RowCluster> = Vec::new();
    for (idx, aabb) in indexed {
        if let Some(last_row) = rows.last_mut() {
            if last_row.matches(aabb) {
                last_row.push(idx, aabb);
                continue;
            }
        }
        rows.push(RowCluster::new(idx, aabb));
    }

    rows.sort_by(|a, b| a.mean_cy().total_cmp(&b.mean_cy()));

    let mut order: Vec<usize> = Vec::with_capacity(boxes.len());
    for mut row in rows {
        row.indices
            .sort_by(|(_, a), (_, b)| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
        for (idx, _) in row.indices {
            order.push(idx);
        }
    }

    let old = std::mem::take(boxes);
    let mut slots: Vec<Option<DetectedBox>> = old.into_iter().map(Some).collect();
    boxes.reserve(order.len());
    for idx in order {
        if let Some(b) = slots[idx].take() {
            boxes.push(b);
        }
    }
}

#[inline]
fn dist_f32(a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    (dx * dx + dy * dy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint_rect(map: &mut [f32], w: usize, x0: usize, y0: usize, x1: usize, y1: usize, val: f32) {
        for y in y0..y1 {
            for x in x0..x1 {
                map[y * w + x] = val;
            }
        }
    }

    #[test]
    fn extracts_and_unclips_synthetic_white_bar() {
        let w = 256usize;
        let h = 96usize;
        let mut prob = vec![0.02_f32; w * h];
        // Synthetic DBNet shrunk text kernel: x in [40..180) (140px), y in [36..52) (16px)
        paint_rect(&mut prob, w, 40, 36, 180, 52, 0.94);

        let cfg = DbPostProcessConfig::default();
        let boxes = extract_boxes(&prob, w, h, 1.0, 1.0, w as f32, h as f32, &cfg);
        assert_eq!(boxes.len(), 1);

        let b = &boxes[0];
        assert!(b.score > 0.90, "expected high mean score, got {}", b.score);

        // Verify unclipping expanded outward beyond [40..179] x [36..51]
        let [min_x, min_y, max_x, max_y] = b.aabb();
        assert!(min_x < 35.0, "expected left unclip < 35, got {min_x}");
        assert!(max_x > 184.0, "expected right unclip > 184, got {max_x}");
        assert!(min_y < 30.0, "expected top unclip < 30, got {min_y}");
        assert!(max_y > 57.0, "expected bottom unclip > 57, got {max_y}");

        // Verify clockwise TL -> TR -> BR -> BL corner order
        let [tl, tr, br, bl] = b.polygon;
        assert!(tl[0] < tr[0] && (tl[1] - tr[1]).abs() < 1.0);
        assert!(br[0] > bl[0] && br[1] > tr[1]);
        assert!(bl[1] > tl[1] && (bl[0] - tl[0]).abs() < 1.0);
    }

    #[test]
    fn filters_low_score_and_tiny_noise_regions() {
        let w = 160usize;
        let h = 96usize;
        let mut prob = vec![0.0_f32; w * h];
        // Above thresh (0.3) but below box_thresh (0.6) -> rejected
        paint_rect(&mut prob, w, 20, 20, 90, 36, 0.45);
        // Tiny 2x2 high-prob speck -> rejected by min_size
        paint_rect(&mut prob, w, 120, 60, 122, 62, 0.99);

        let boxes = extract_boxes(
            &prob,
            w,
            h,
            1.0,
            1.0,
            w as f32,
            h as f32,
            &DbPostProcessConfig::default(),
        );
        assert!(boxes.is_empty(), "expected 0 boxes, got {boxes:?}");
    }

    #[test]
    fn detects_edge_touching_bar_and_sorts_multi_row_reading_order() {
        let w = 256usize;
        let h = 128usize;
        let mut prob = vec![0.0_f32; w * h];

        // Row 0 left (touches x=0, y=0!) and Row 0 right (slightly shifted down by 2px)
        paint_rect(&mut prob, w, 0, 0, 70, 14, 0.92);
        paint_rect(&mut prob, w, 130, 2, 210, 16, 0.92);

        // Row 1 right and Row 1 left
        paint_rect(&mut prob, w, 140, 70, 220, 84, 0.92);
        paint_rect(&mut prob, w, 20, 72, 95, 86, 0.92);

        let boxes = extract_boxes(
            &prob,
            w,
            h,
            1.0,
            1.0,
            w as f32,
            h as f32,
            &DbPostProcessConfig::default(),
        );
        assert_eq!(boxes.len(), 4);

        let aabbs: Vec<[f32; 4]> = boxes.iter().map(DetectedBox::aabb).collect();
        // First two boxes are row 0 (left then right)
        assert!(aabbs[0][0] < aabbs[1][0]);
        assert!(aabbs[0][1] < 20.0 && aabbs[1][1] < 20.0);
        // Next two boxes are row 1 (left then right)
        assert!(aabbs[2][0] < aabbs[3][0]);
        assert!(aabbs[2][1] > 50.0 && aabbs[3][1] > 50.0);
    }
}
