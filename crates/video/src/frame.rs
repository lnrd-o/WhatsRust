/// One picture in NV12: full-size brightness, then half-size colour pairs.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// Three bytes per pixel, for showing on screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Frame {
    /// A black picture. Both sides must be even.
    pub fn black(width: usize, height: usize) -> Self {
        let mut data = vec![16; width * height];
        data.resize(width * height * 3 / 2, 128);
        Self { width, height, data }
    }

    /// Copies out of a decoder's or camera's padded buffer.
    pub(crate) fn from_padded(
        source: &[u8],
        (stride, rows): (usize, usize),
        (width, height): (usize, usize),
    ) -> Option<Self> {
        let (width, height) = (width & !1, height & !1);
        if width == 0
            || height == 0
            || stride < width
            || rows < height
            || source.len() < stride * rows + stride * (height / 2 - 1) + width
        {
            return None;
        }
        let mut data = Vec::with_capacity(width * height * 3 / 2);
        for y in 0..height {
            data.extend_from_slice(&source[y * stride..][..width]);
        }
        for y in 0..height / 2 {
            data.extend_from_slice(&source[(rows + y) * stride..][..width]);
        }
        Some(Self { width, height, data })
    }

    /// Turned clockwise by quarter turns.
    pub fn turned(self, quarters: u8) -> Self {
        let (w, h) = (self.width, self.height);
        let (width, height) = if quarters % 2 == 1 { (h, w) } else { (w, h) };
        if quarters.is_multiple_of(4) {
            return self;
        }
        // Where the pixel at (x, y) of the result comes from, in a w × h plane.
        let from = |x: usize, y: usize, w: usize, h: usize| match quarters % 4 {
            1 => (y, h - 1 - x),
            2 => (w - 1 - x, h - 1 - y),
            _ => (w - 1 - y, x),
        };
        let mut data = Vec::with_capacity(self.data.len());
        for y in 0..height {
            for x in 0..width {
                let (sx, sy) = from(x, y, w, h);
                data.push(self.data[sy * w + sx]);
            }
        }
        let colour = &self.data[w * h..];
        for y in 0..height / 2 {
            for x in 0..width / 2 {
                let (sx, sy) = from(x, y, w / 2, h / 2);
                let at = sy * w + sx * 2;
                data.extend_from_slice(&colour[at..at + 2]);
            }
        }
        Self { width, height, data }
    }

    /// Draws `other` as large as fits inside the given area, keeping its shape.
    pub fn draw(&mut self, other: &Self, (left, top, wide, high): (usize, usize, usize, usize)) {
        let scale = (wide as f64 / other.width as f64).min(high as f64 / other.height as f64);
        let width = ((other.width as f64 * scale) as usize & !1).min(wide);
        let height = ((other.height as f64 * scale) as usize & !1).min(high);
        let left = (left + (wide - width) / 2) & !1;
        let top = (top + (high - height) / 2) & !1;
        if width == 0 || height == 0 || left + width > self.width || top + height > self.height {
            return;
        }
        let columns: Vec<usize> = (0..width).map(|x| x * other.width / width).collect();
        for y in 0..height {
            let row = &other.data[y * other.height / height * other.width..][..other.width];
            let target = &mut self.data[(top + y) * self.width + left..][..width];
            for (pixel, &x) in target.iter_mut().zip(&columns) {
                *pixel = row[x];
            }
        }
        let (own, others) = (self.width * self.height, other.width * other.height);
        for y in 0..height / 2 {
            let from = others + y * (other.height / 2) / (height / 2) * other.width;
            let row = &other.data[from..][..other.width];
            let to = own + (top / 2 + y) * self.width + left;
            let target = &mut self.data[to..][..width];
            for (pair, &x) in target.chunks_exact_mut(2).zip(columns.iter().step_by(2)) {
                pair.copy_from_slice(&row[x & !1..][..2]);
            }
        }
    }

    /// Converts for display, shrunk to at most `limit` pixels wide or high.
    pub fn to_rgb(&self, limit: usize) -> Rgb {
        let largest = self.width.max(self.height);
        let (width, height) = if largest > limit {
            ((self.width * limit / largest).max(1), (self.height * limit / largest).max(1))
        } else {
            (self.width, self.height)
        };
        let colour = &self.data[self.width * self.height..];
        let mut data = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            let sy = y * self.height / height;
            for x in 0..width {
                let sx = x * self.width / width;
                let at = sy / 2 * self.width + (sx & !1);
                let luma = 298 * (i32::from(self.data[sy * self.width + sx]) - 16);
                let (u, v) = (i32::from(colour[at]) - 128, i32::from(colour[at + 1]) - 128);
                let byte = |value: i32| ((value + 128) >> 8).clamp(0, 255) as u8;
                data.extend_from_slice(&[
                    byte(luma + 409 * v),
                    byte(luma - 100 * u - 208 * v),
                    byte(luma + 516 * u),
                ]);
            }
        }
        Rgb { width: width as u32, height: height as u32, data }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(width: usize, height: usize) -> Frame {
        let mut frame = Frame::black(width, height);
        for (index, byte) in frame.data.iter_mut().enumerate() {
            *byte = (index % 200) as u8 + 20;
        }
        frame
    }

    #[test]
    fn four_quarter_turns_change_nothing() {
        let frame = numbered(8, 4);
        let mut turned = frame.clone();
        for _ in 0..4 {
            turned = turned.turned(1);
        }
        assert_eq!(turned, frame);
        assert_eq!(frame.clone().turned(1).turned(2), frame.clone().turned(3));
        assert_eq!((frame.clone().turned(1).width, frame.turned(1).height), (4, 8));
    }

    #[test]
    fn a_clockwise_turn_moves_the_top_left_to_the_top_right() {
        let mut frame = Frame::black(4, 2);
        frame.data[0] = 200;
        let turned = frame.turned(1);
        assert_eq!(turned.data[1], 200);
    }

    #[test]
    fn drawing_keeps_the_shape_and_leaves_bars() {
        let mut canvas = Frame::black(16, 8);
        let mut tall = Frame::black(4, 8);
        tall.data[..32].fill(200);
        canvas.draw(&tall, (0, 0, 16, 8));
        assert_eq!(&canvas.data[..16], &[
            16, 16, 16, 16, 16, 16, 200, 200, 200, 200, 16, 16, 16, 16, 16, 16
        ]);
    }

    #[test]
    fn black_and_white_convert_exactly() {
        let mut frame = Frame::black(4, 2);
        frame.data[..4].fill(235);
        let rgb = frame.to_rgb(100);
        assert_eq!(&rgb.data[..3], &[255, 255, 255]);
        assert_eq!(&rgb.data[12..15], &[0, 0, 0]);
        assert_eq!(numbered(64, 32).to_rgb(16).width, 16);
    }

    #[test]
    fn short_buffers_are_refused() {
        assert!(Frame::from_padded(&[0; 10], (8, 8), (8, 8)).is_none());
        assert!(Frame::from_padded(&[0; 96], (8, 8), (6, 6)).is_some());
    }
}
