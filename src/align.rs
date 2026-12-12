//! Star alignment of previews to a reference preview, for blinking.
//!
//! Stars are detected on a half-size grey image (tile background and noise,
//! local maxima, centroids), matched by triangles whose side ratios do not
//! change with shift and rotation (Valdes et al. 1995), and the rigid transform
//! (rotation and shift, no scale, no mirroring) is fitted to the agreeing star
//! pairs and refined by least squares. Nothing here touches egui.

/// A detected star in preview pixel coordinates (after orientation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Star {
    pub x: f32,
    pub y: f32,
    /// Sum of the pixel values above the background.
    pub flux: f32,
}

/// Maps preview pixel coordinates of a frame onto the reference frame:
/// `reference = R(angle) · frame + (tx, ty)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// Rotation in radians.
    pub angle: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Transform {
    pub const IDENTITY: Self = Self {
        angle: 0.0,
        tx: 0.0,
        ty: 0.0,
    };

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let (sin, cos) = self.angle.sin_cos();
        (cos * x - sin * y + self.tx, sin * x + cos * y + self.ty)
    }
}

/// Stars kept per image, brightest first.
pub const MAX_STARS: usize = 40;
/// Star pairs that must agree before a transform is accepted.
pub const MIN_INLIERS: usize = 6;
/// Background tile size on the half-size image.
const TILE: usize = 32;
/// Detection threshold above the background, in noise units.
const THRESHOLD_SIGMA: f32 = 5.0;
/// Distance (full-size pixels) within which a star pair agrees with a transform.
const INLIER_DISTANCE: f64 = 2.5;

/// Detects up to [`MAX_STARS`] stars of an RGBA preview.
pub fn detect_stars(image: &image::RgbaImage) -> Vec<Star> {
    let (width, height) = (image.width() as usize / 2, image.height() as usize / 2);
    if width < 16 || height < 16 {
        return vec![];
    }
    // Half-size grey image: the mean of each 2x2 block of the channel means.
    let mut grey = vec![0f32; width * height];
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0u32;
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let pixel = image.get_pixel((2 * x + dx) as u32, (2 * y + dy) as u32).0;
                sum += u32::from(pixel[0]) + u32::from(pixel[1]) + u32::from(pixel[2]);
            }
            grey[y * width + x] = sum as f32 / 12.0;
        }
    }
    let (background, noise) = tile_background(&grey, width, height);
    let at = |x: usize, y: usize| grey[y * width + x];
    let tile = |x: usize, y: usize| (y / TILE) * width.div_ceil(TILE) + x / TILE;
    let mut stars = vec![];
    for y in 3..height - 3 {
        for x in 3..width - 3 {
            let t = tile(x, y);
            let (bg, sigma) = (background[t], noise[t]);
            let value = at(x, y);
            if value < bg + THRESHOLD_SIGMA * sigma {
                continue;
            }
            // A local maximum of its 5x5 neighbourhood (ties broken by position).
            let mut maximum = true;
            'scan: for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    if (dx, dy) == (0, 0) {
                        continue;
                    }
                    let other = at((x as i32 + dx) as usize, (y as i32 + dy) as usize);
                    if other > value || (other == value && (dy, dx) < (0, 0)) {
                        maximum = false;
                        break 'scan;
                    }
                }
            }
            if !maximum {
                continue;
            }
            // Hot pixels have no bright neighbours; stars have several.
            let bright = [
                (-1, 0),
                (1, 0),
                (0, -1),
                (0, 1),
                (-1, -1),
                (1, 1),
                (-1, 1),
                (1, -1),
            ]
            .iter()
            .filter(|(dx, dy)| {
                at((x as i32 + dx) as usize, (y as i32 + dy) as usize)
                    > bg + 0.5 * THRESHOLD_SIGMA * sigma
            })
            .count();
            if bright < 3 {
                continue;
            }
            let (mut sx, mut sy, mut flux) = (0f32, 0f32, 0f32);
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let weight =
                        (at((x as i32 + dx) as usize, (y as i32 + dy) as usize) - bg).max(0.0);
                    sx += weight * (x as i32 + dx) as f32;
                    sy += weight * (y as i32 + dy) as f32;
                    flux += weight;
                }
            }
            if flux > 0.0 {
                // Centre of a half-size pixel in full-size coordinates.
                stars.push(Star {
                    x: 2.0 * sx / flux + 0.5,
                    y: 2.0 * sy / flux + 0.5,
                    flux,
                });
            }
        }
    }
    stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
    stars.truncate(MAX_STARS);
    stars
}

/// Median background and MAD noise (at least 1 grey level) per tile.
fn tile_background(grey: &[f32], width: usize, height: usize) -> (Vec<f32>, Vec<f32>) {
    let (columns, rows) = (width.div_ceil(TILE), height.div_ceil(TILE));
    let mut background = Vec::with_capacity(columns * rows);
    let mut noise = Vec::with_capacity(columns * rows);
    let mut values = Vec::with_capacity(TILE * TILE);
    for row in 0..rows {
        for column in 0..columns {
            values.clear();
            for y in row * TILE..((row + 1) * TILE).min(height) {
                values.extend_from_slice(
                    &grey[y * width + column * TILE..y * width + ((column + 1) * TILE).min(width)],
                );
            }
            let median = median_of(&mut values);
            for value in &mut values {
                *value = (*value - median).abs();
            }
            background.push(median);
            noise.push((1.4826 * median_of(&mut values)).max(1.0));
        }
    }
    (background, noise)
}

fn median_of(values: &mut [f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let middle = values.len() / 2;
    *values
        .select_nth_unstable_by(middle, |a, b| a.total_cmp(b))
        .1
}

/// A triangle of three stars with its shape and its vertices ordered so that
/// vertex `k` is opposite the `k`-th shortest side.
struct Triangle {
    /// Shortest / longest and middle / longest side.
    shape: (f64, f64),
    longest: f64,
    vertices: [usize; 3],
}

fn triangles(stars: &[Star]) -> Vec<Triangle> {
    const NEIGHBOURS: usize = 6;
    let distance = |a: usize, b: usize| {
        f64::from(stars[a].x - stars[b].x).hypot(f64::from(stars[a].y - stars[b].y))
    };
    let mut seen = std::collections::HashSet::new();
    let mut result = vec![];
    for i in 0..stars.len() {
        let mut others: Vec<usize> = (0..stars.len()).filter(|j| *j != i).collect();
        others.sort_by(|a, b| distance(i, *a).total_cmp(&distance(i, *b)));
        others.truncate(NEIGHBOURS);
        for (n, &j) in others.iter().enumerate() {
            for &k in &others[n + 1..] {
                let mut key = [i, j, k];
                key.sort_unstable();
                if !seen.insert(key) {
                    continue;
                }
                // Side opposite each vertex.
                let mut sides = [
                    (distance(key[1], key[2]), key[0]),
                    (distance(key[0], key[2]), key[1]),
                    (distance(key[0], key[1]), key[2]),
                ];
                sides.sort_by(|a, b| a.0.total_cmp(&b.0));
                let longest = sides[2].0;
                // Very small or degenerate (thin or isosceles) triangles have no
                // reliable vertex order.
                if longest < 20.0
                    || sides[0].0 / longest < 0.1
                    || sides[1].0 - sides[0].0 < 0.02 * longest
                    || sides[2].0 - sides[1].0 < 0.02 * longest
                {
                    continue;
                }
                result.push(Triangle {
                    shape: (sides[0].0 / longest, sides[1].0 / longest),
                    longest,
                    vertices: [sides[0].1, sides[1].1, sides[2].1],
                });
            }
        }
    }
    result
}

/// The rigid transform that maps `frame` stars onto `reference` stars, or `None`
/// when fewer than [`MIN_INLIERS`] star pairs agree.
pub fn align(frame: &[Star], reference: &[Star]) -> Option<Transform> {
    if frame.len() < MIN_INLIERS || reference.len() < MIN_INLIERS {
        return None;
    }
    let frame_triangles = triangles(frame);
    let reference_triangles = triangles(reference);
    // Votes for star correspondences from triangles of the same shape and size.
    let mut votes = vec![vec![0u32; reference.len()]; frame.len()];
    for a in &frame_triangles {
        for b in &reference_triangles {
            if (a.shape.0 - b.shape.0).abs() < 0.01
                && (a.shape.1 - b.shape.1).abs() < 0.01
                && (a.longest / b.longest - 1.0).abs() < 0.02
            {
                for k in 0..3 {
                    votes[a.vertices[k]][b.vertices[k]] += 1;
                }
            }
        }
    }
    let mut pairs: Vec<(usize, usize, u32)> = votes
        .iter()
        .enumerate()
        .filter_map(|(i, row)| {
            let (j, count) = row.iter().enumerate().max_by_key(|(_, count)| **count)?;
            (*count > 0).then_some((i, j, *count))
        })
        .collect();
    pairs.sort_by_key(|pair| std::cmp::Reverse(pair.2));
    pairs.truncate(30);
    if pairs.len() < MIN_INLIERS {
        return None;
    }
    let point = |stars: &[Star], i: usize| (f64::from(stars[i].x), f64::from(stars[i].y));
    let inliers = |transform: &Transform| -> Vec<(usize, usize)> {
        pairs
            .iter()
            .filter(|(i, j, _)| {
                let (x, y) = point(frame, *i);
                let (rx, ry) = point(reference, *j);
                let (px, py) = transform.apply(x, y);
                (px - rx).hypot(py - ry) < INLIER_DISTANCE
            })
            .map(|(i, j, _)| (*i, *j))
            .collect()
    };
    // Every two candidate pairs define a rigid transform; keep the one most
    // pairs agree with (deterministic, at most 435 candidates).
    let mut best: Vec<(usize, usize)> = vec![];
    for (n, a) in pairs.iter().enumerate() {
        for b in &pairs[n + 1..] {
            let (p1, p2) = (point(frame, a.0), point(frame, b.0));
            let (q1, q2) = (point(reference, a.1), point(reference, b.1));
            let (dp, dq) = ((p2.0 - p1.0, p2.1 - p1.1), (q2.0 - q1.0, q2.1 - q1.1));
            let (lp, lq) = (dp.0.hypot(dp.1), dq.0.hypot(dq.1));
            if lp < 20.0 || (lp / lq - 1.0).abs() > 0.02 {
                continue;
            }
            let angle = dq.1.atan2(dq.0) - dp.1.atan2(dp.0);
            let (sin, cos) = angle.sin_cos();
            let candidate = Transform {
                angle,
                tx: q1.0 - (cos * p1.0 - sin * p1.1),
                ty: q1.1 - (sin * p1.0 + cos * p1.1),
            };
            let agreeing = inliers(&candidate);
            if agreeing.len() > best.len() {
                best = agreeing;
            }
        }
    }
    if best.len() < MIN_INLIERS {
        return None;
    }
    let refined = fit_rigid(&best, frame, reference);
    (inliers(&refined).len() >= MIN_INLIERS).then_some(refined)
}

/// Least-squares rigid transform (2-D Kabsch) for matched star pairs.
fn fit_rigid(pairs: &[(usize, usize)], frame: &[Star], reference: &[Star]) -> Transform {
    let n = pairs.len() as f64;
    let (mut fx, mut fy, mut rx, mut ry) = (0.0, 0.0, 0.0, 0.0);
    for (i, j) in pairs {
        fx += f64::from(frame[*i].x);
        fy += f64::from(frame[*i].y);
        rx += f64::from(reference[*j].x);
        ry += f64::from(reference[*j].y);
    }
    let (fx, fy, rx, ry) = (fx / n, fy / n, rx / n, ry / n);
    let (mut dot, mut cross) = (0.0, 0.0);
    for (i, j) in pairs {
        let (ax, ay) = (f64::from(frame[*i].x) - fx, f64::from(frame[*i].y) - fy);
        let (bx, by) = (
            f64::from(reference[*j].x) - rx,
            f64::from(reference[*j].y) - ry,
        );
        dot += ax * bx + ay * by;
        cross += ax * by - ay * bx;
    }
    let angle = cross.atan2(dot);
    let (sin, cos) = angle.sin_cos();
    Transform {
        angle,
        tx: rx - (cos * fx - sin * fy),
        ty: ry - (sin * fx + cos * fy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dark, slightly noisy sky with Gaussian stars at `stars` (x, y, peak).
    fn sky(width: u32, height: u32, stars: &[(f64, f64, f64)], seed: u64) -> image::RgbaImage {
        let mut state = seed;
        let mut noise = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) % 7) as f64 - 3.0
        };
        image::RgbaImage::from_fn(width, height, |x, y| {
            let mut value = 30.0 + noise();
            for (sx, sy, peak) in stars {
                let d2 = (f64::from(x) - sx).powi(2) + (f64::from(y) - sy).powi(2);
                if d2 < 100.0 {
                    value += peak * (-d2 / (2.0 * 2.2 * 2.2)).exp();
                }
            }
            let v = value.clamp(0.0, 255.0) as u8;
            image::Rgba([v, v, v, 255])
        })
    }

    /// A reproducible random star field.
    fn field(count: usize, width: f64, height: f64) -> Vec<(f64, f64, f64)> {
        let mut state = 7u64;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        (0..count)
            .map(|_| {
                (
                    40.0 + next() * (width - 80.0),
                    40.0 + next() * (height - 80.0),
                    60.0 + next() * 180.0,
                )
            })
            .collect()
    }

    #[test]
    fn stars_are_found_at_their_positions_and_hot_pixels_are_ignored() {
        let truth = field(25, 800.0, 600.0);
        let mut image = sky(800, 600, &truth, 1);
        image.put_pixel(400, 300, image::Rgba([255, 255, 255, 255]));
        let stars = detect_stars(&image);
        assert!(stars.len() >= 20, "{}", stars.len());
        for star in &stars {
            let nearest = truth
                .iter()
                .map(|(x, y, _)| (f64::from(star.x) - x).hypot(f64::from(star.y) - y))
                .fold(f64::MAX, f64::min);
            assert!(nearest < 1.0, "{star:?} is {nearest} px from a star");
        }
        assert!(detect_stars(&sky(800, 600, &[], 2)).len() < MIN_INLIERS);
        assert!(detect_stars(&image::RgbaImage::new(10, 10)).is_empty());
    }

    #[test]
    fn shift_and_rotation_are_recovered() {
        let reference_stars = field(35, 1200.0, 900.0);
        let reference = detect_stars(&sky(1200, 900, &reference_stars, 3));
        // The frame sees the sky rotated by 1.5° and shifted by (+23.4, -11.7).
        let truth = Transform {
            angle: 1.5f64.to_radians(),
            tx: 23.4,
            ty: -11.7,
        };
        let (sin, cos) = (-truth.angle).sin_cos();
        let frame_stars: Vec<_> = reference_stars
            .iter()
            .map(|(x, y, peak)| {
                // frame = R(-angle) · (reference - t)
                let (dx, dy) = (x - truth.tx, y - truth.ty);
                (cos * dx - sin * dy, sin * dx + cos * dy, *peak)
            })
            .collect();
        let frame = detect_stars(&sky(1200, 900, &frame_stars, 4));
        let found = align(&frame, &reference).expect("aligned");
        assert!(
            (found.angle - truth.angle).abs().to_degrees() < 0.05,
            "{found:?}"
        );
        // Check the mapping itself at the image corners, where rotation errors show.
        for (x, y) in [(0.0, 0.0), (1200.0, 0.0), (0.0, 900.0), (1200.0, 900.0)] {
            let (fx, fy) = found.apply(x, y);
            let (tx, ty) = truth.apply(x, y);
            assert!(
                (fx - tx).hypot(fy - ty) < 0.5,
                "{x},{y}: {fx},{fy} vs {tx},{ty}"
            );
        }
        // A frame aligned to itself gives the identity.
        let same = align(&reference, &reference).unwrap();
        assert!(same.angle.abs() < 1e-9 && same.tx.abs() < 1e-6 && same.ty.abs() < 1e-6);
    }

    #[test]
    fn unrelated_or_rescaled_frames_are_not_aligned() {
        let reference = detect_stars(&sky(1200, 900, &field(35, 1200.0, 900.0), 5));
        let other: Vec<_> = field(70, 1200.0, 900.0).into_iter().skip(35).collect();
        assert_eq!(
            align(&detect_stars(&sky(1200, 900, &other, 6)), &reference),
            None
        );
        // Another image scale (another camera): only shift and rotation are allowed.
        let scaled: Vec<_> = field(35, 1200.0, 900.0)
            .into_iter()
            .map(|(x, y, peak)| (x * 0.8, y * 0.8, peak))
            .collect();
        assert_eq!(
            align(&detect_stars(&sky(1200, 900, &scaled, 7)), &reference),
            None
        );
        assert_eq!(align(&[], &reference), None);
    }
}
