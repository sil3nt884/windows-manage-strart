//! Squarified treemap layout (Bruls, Huizing and van Wijk): rectangles whose areas are
//! proportional to sizes, with aspect ratios kept close to 1.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Lays out `sizes` (any order; zero sizes get no rectangle) inside `bounds`. Returns
/// `(index into sizes, rectangle)`.
pub fn layout(sizes: &[u64], bounds: Rect) -> Vec<(usize, Rect)> {
    let mut items: Vec<(usize, f64)> = sizes.iter().enumerate().filter(|(_, s)| **s > 0).map(|(i, s)| (i, *s as f64)).collect();
    items.sort_by(|a, b| b.1.total_cmp(&a.1));
    let total: f64 = items.iter().map(|i| i.1).sum();
    if total <= 0.0 || bounds.w <= 0.0 || bounds.h <= 0.0 {
        return Vec::new();
    }
    let scale = bounds.w * bounds.h / total;
    let areas: Vec<(usize, f64)> = items.into_iter().map(|(i, s)| (i, s * scale)).collect();
    let mut out = Vec::with_capacity(areas.len());
    let mut rect = bounds;
    let mut start = 0;
    while start < areas.len() {
        let side = rect.w.min(rect.h);
        let mut end = start + 1;
        let mut best = worst(&areas[start..end], side);
        while end < areas.len() {
            let next = worst(&areas[start..=end], side);
            if next > best {
                break;
            }
            best = next;
            end += 1;
        }
        let row = &areas[start..end];
        let row_area: f64 = row.iter().map(|r| r.1).sum();
        if rect.w >= rect.h {
            // A column on the left.
            let w = if rect.h > 0.0 { row_area / rect.h } else { 0.0 };
            let mut y = rect.y;
            for (i, a) in row {
                let h = if w > 0.0 { a / w } else { 0.0 };
                out.push((*i, Rect { x: rect.x, y, w, h }));
                y += h;
            }
            rect = Rect { x: rect.x + w, y: rect.y, w: (rect.w - w).max(0.0), h: rect.h };
        } else {
            // A row on top.
            let h = if rect.w > 0.0 { row_area / rect.w } else { 0.0 };
            let mut x = rect.x;
            for (i, a) in row {
                let w = if h > 0.0 { a / h } else { 0.0 };
                out.push((*i, Rect { x, y: rect.y, w, h }));
                x += w;
            }
            rect = Rect { x: rect.x, y: rect.y + h, w: rect.w, h: (rect.h - h).max(0.0) };
        }
        start = end;
    }
    out
}

fn worst(row: &[(usize, f64)], side: f64) -> f64 {
    let sum: f64 = row.iter().map(|r| r.1).sum();
    let (min, max) = row.iter().fold((f64::MAX, 0.0f64), |(lo, hi), r| (lo.min(r.1), hi.max(r.1)));
    if sum <= 0.0 || min <= 0.0 {
        return f64::MAX;
    }
    let s2 = side * side;
    let sum2 = sum * sum;
    (s2 * max / sum2).max(sum2 / (s2 * min))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_are_proportional_and_inside_the_bounds() {
        let sizes = [600u64, 0, 100, 300, 50, 25, 25, 900];
        let bounds = Rect { x: 10.0, y: 20.0, w: 400.0, h: 200.0 };
        let r = layout(&sizes, bounds);
        assert_eq!(r.len(), 7, "zero sizes get no rectangle");
        let total: u64 = sizes.iter().sum();
        let mut covered = 0.0;
        for (i, rect) in &r {
            let expected = sizes[*i] as f64 / total as f64 * 80_000.0;
            assert!((rect.w * rect.h - expected).abs() < 1e-6 * 80_000.0, "{i}: {rect:?}");
            assert!(rect.x >= 10.0 - 1e-9 && rect.y >= 20.0 - 1e-9 && rect.x + rect.w <= 410.0 + 1e-6 && rect.y + rect.h <= 220.0 + 1e-6);
            covered += rect.w * rect.h;
        }
        assert!((covered - 80_000.0).abs() < 1e-3);
        // Squarified: no sliver worse than 1:8 here.
        for (_, rect) in &r {
            assert!(rect.w.max(rect.h) / rect.w.min(rect.h) < 8.0, "{rect:?}");
        }
    }

    #[test]
    fn degenerate_inputs() {
        assert!(layout(&[], Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0 }).is_empty());
        assert!(layout(&[5], Rect { x: 0.0, y: 0.0, w: 0.0, h: 10.0 }).is_empty());
        let one = layout(&[5], Rect { x: 0.0, y: 0.0, w: 10.0, h: 4.0 });
        assert_eq!(one, vec![(0, Rect { x: 0.0, y: 0.0, w: 10.0, h: 4.0 })]);
    }
}
