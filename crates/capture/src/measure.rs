//! Pixel ruler edge scan: from a point on a still frame, walk left, right,
//! up and down until the colour changes by more than a threshold.
//!
//! Pure logic over a packed 4-byte-per-pixel buffer. Channel order does not
//! matter (BGRA and RGBA give the same answer); alpha is ignored.

/// Largest per-channel difference that still counts as "the same colour".
/// Absorbs JPEG-ish noise and subpixel antialiasing on flat fills.
pub const DEFAULT_THRESHOLD: u8 = 24;

/// A borrowed 4-byte-per-pixel image.
#[derive(Clone, Copy, Debug)]
pub struct PixelGrid<'a> {
    pub bytes: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Bytes per row, at least `width * 4`.
    pub stride: u32,
}

/// Inclusive pixel coordinates of the last pixel on each side that still
/// belongs to the measured run. Width is `right - left + 1`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Edges {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

impl Edges {
    /// Horizontal span in pixels, both ends included.
    pub fn width(&self) -> u32 {
        self.right - self.left + 1
    }

    /// Vertical span in pixels, both ends included.
    pub fn height(&self) -> u32 {
        self.bottom - self.top + 1
    }
}

impl PixelGrid<'_> {
    fn pixel(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let start = y as usize * self.stride as usize + x as usize * 4;
        let px = self.bytes.get(start..start + 3)?;
        Some([px[0], px[1], px[2]])
    }
}

/// True when every channel differs by at most `threshold`.
pub fn same_colour(a: [u8; 3], b: [u8; 3], threshold: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= threshold)
}

/// Walk from `(x, y)` one step at a time by `(dx, dy)` while the pixel matches
/// `reference`, returning the last matching coordinate on the walked axis.
fn walk(
    grid: &PixelGrid,
    x: u32,
    y: u32,
    dx: i32,
    dy: i32,
    reference: [u8; 3],
    threshold: u8,
) -> u32 {
    let (mut cx, mut cy) = (x, y);
    while let (Some(nx), Some(ny)) = (cx.checked_add_signed(dx), cy.checked_add_signed(dy)) {
        match grid.pixel(nx, ny) {
            Some(colour) if same_colour(colour, reference, threshold) => (cx, cy) = (nx, ny),
            _ => break,
        }
    }
    if dx != 0 { cx } else { cy }
}

/// One direction: the inner edge is the last pixel with the start colour.
/// With `outer`, also cross the band that stopped the walk (a border line)
/// and stop at its far side, so the span includes the borders.
fn scan(
    grid: &PixelGrid,
    x: u32,
    y: u32,
    (dx, dy): (i32, i32),
    start: [u8; 3],
    threshold: u8,
    outer: bool,
) -> u32 {
    let inner = walk(grid, x, y, dx, dy, start, threshold);
    if !outer {
        return inner;
    }
    let (bx, by) = if dx != 0 { (inner, y) } else { (x, inner) };
    let (Some(nx), Some(ny)) = (bx.checked_add_signed(dx), by.checked_add_signed(dy)) else {
        return inner;
    };
    match grid.pixel(nx, ny) {
        Some(border) => walk(grid, nx, ny, dx, dy, border, threshold),
        None => inner,
    }
}

/// Edges of the same-coloured run through `(x, y)`, `None` off the image.
pub fn measure_edges(
    grid: &PixelGrid,
    x: u32,
    y: u32,
    threshold: u8,
    outer: bool,
) -> Option<Edges> {
    let start = grid.pixel(x, y)?;
    let go = |dir| scan(grid, x, y, dir, start, threshold, outer);
    Some(Edges {
        left: go((-1, 0)),
        right: go((1, 0)),
        top: go((0, -1)),
        bottom: go((0, 1)),
    })
}

/// Text the ruler shows and copies for a span: `"123 px"`.
pub fn distance_label(pixels: u32) -> String {
    format!("{pixels} px")
}

/// Text for a box: `"W x H"`.
pub fn size_label(width: u32, height: u32) -> String {
    format!("{width} x {height}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: [u8; 3] = [255, 255, 255];
    const K: [u8; 3] = [0, 0, 0];
    const R: [u8; 3] = [0, 0, 200];

    /// 10x8 white image with `paint` applied per pixel.
    fn image(paint: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for y in 0..8 {
            for x in 0..10 {
                let [a, b, c] = paint(x, y);
                bytes.extend_from_slice(&[a, b, c, 255]);
            }
        }
        bytes
    }

    fn grid(bytes: &[u8]) -> PixelGrid<'_> {
        PixelGrid {
            bytes,
            width: 10,
            height: 8,
            stride: 40,
        }
    }

    #[test]
    fn flat_image_reaches_the_image_bounds() {
        let bytes = image(|_, _| W);
        let e = measure_edges(&grid(&bytes), 4, 3, DEFAULT_THRESHOLD, false).unwrap();
        assert_eq!(
            e,
            Edges {
                left: 0,
                right: 9,
                top: 0,
                bottom: 7
            }
        );
        assert_eq!((e.width(), e.height()), (10, 8));
    }

    #[test]
    fn stops_at_a_black_box_on_each_side() {
        // Black frame: columns 1 and 8, rows 1 and 6.
        let bytes = image(|x, y| {
            if x == 1 || x == 8 || y == 1 || y == 6 {
                K
            } else {
                W
            }
        });
        let e = measure_edges(&grid(&bytes), 4, 3, DEFAULT_THRESHOLD, false).unwrap();
        assert_eq!(
            e,
            Edges {
                left: 2,
                right: 7,
                top: 2,
                bottom: 5
            }
        );
        assert_eq!((e.width(), e.height()), (6, 4));
    }

    #[test]
    fn outer_crosses_the_border_band() {
        // Two-pixel red border on the left (cols 0-1), one pixel elsewhere.
        let bytes = image(|x, y| {
            if x <= 1 || x == 9 || y == 0 || y == 7 {
                R
            } else {
                W
            }
        });
        let inner = measure_edges(&grid(&bytes), 5, 4, DEFAULT_THRESHOLD, false).unwrap();
        assert_eq!(
            inner,
            Edges {
                left: 2,
                right: 8,
                top: 1,
                bottom: 6
            }
        );
        let outer = measure_edges(&grid(&bytes), 5, 4, DEFAULT_THRESHOLD, true).unwrap();
        assert_eq!(
            outer,
            Edges {
                left: 0,
                right: 9,
                top: 0,
                bottom: 7
            }
        );
    }

    #[test]
    fn outer_at_the_image_edge_stays_inner() {
        let bytes = image(|_, _| W);
        let e = measure_edges(&grid(&bytes), 0, 0, DEFAULT_THRESHOLD, true).unwrap();
        assert_eq!(
            e,
            Edges {
                left: 0,
                right: 9,
                top: 0,
                bottom: 7
            }
        );
    }

    #[test]
    fn threshold_absorbs_small_noise_but_not_real_edges() {
        let noisy = [255 - DEFAULT_THRESHOLD, 255, 255];
        let over = [255 - DEFAULT_THRESHOLD - 1, 255, 255];
        let bytes = image(|x, _| match x {
            6 => noisy,
            8 => over,
            _ => W,
        });
        let e = measure_edges(&grid(&bytes), 2, 2, DEFAULT_THRESHOLD, false).unwrap();
        assert_eq!((e.left, e.right), (0, 7));
        let strict = measure_edges(&grid(&bytes), 2, 2, 0, false).unwrap();
        assert_eq!(strict.right, 5);
    }

    #[test]
    fn threshold_is_per_channel_inclusive() {
        assert!(same_colour([10, 10, 10], [20, 10, 0], 10));
        assert!(!same_colour([10, 10, 10], [21, 10, 10], 10));
        assert!(same_colour([1, 2, 3], [1, 2, 3], 0));
    }

    #[test]
    fn honours_stride_padding_and_rejects_points_off_the_image() {
        // 2x2 image, 12-byte stride (4 bytes of padding per row).
        let mut bytes = vec![0_u8; 24];
        bytes[0..4].copy_from_slice(&[255, 255, 255, 255]);
        bytes[4..8].copy_from_slice(&[255, 255, 255, 255]);
        let g = PixelGrid {
            bytes: &bytes,
            width: 2,
            height: 2,
            stride: 12,
        };
        let e = measure_edges(&g, 0, 0, 0, false).unwrap();
        assert_eq!(
            e,
            Edges {
                left: 0,
                right: 1,
                top: 0,
                bottom: 0
            }
        );
        assert!(measure_edges(&g, 2, 0, 0, false).is_none());
        assert!(measure_edges(&g, 0, 2, 0, false).is_none());
    }

    #[test]
    fn labels() {
        assert_eq!(distance_label(123), "123 px");
        assert_eq!(size_label(40, 7), "40 x 7");
    }
}
