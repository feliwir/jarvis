//! Turning and mirroring: the eight ways a picture can lie (the
//! symmetries of a rectangle), as EXIF's orientation tag names them and as
//! the rotate and flip buttons make them.
//!
//! A [`Turn`] mirrors the picture left to right first (if `flip`), then
//! turns it clockwise a quarter `quarters` times. Turns compose, and map
//! rectangles from the picture before to the picture after, so that a crop
//! made before a turn turns with it.

use image::DynamicImage;
use image::metadata::Orientation;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Turn {
    /// Mirrored left to right, first.
    pub flip: bool,
    /// Then turned clockwise this many quarters (0 to 3).
    pub quarters: u8,
}

/// A rectangle of pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Area {
    pub fn whole(width: u32, height: u32) -> Self {
        Area {
            x: 0,
            y: 0,
            width,
            height,
        }
    }
}

impl Turn {
    pub const NONE: Turn = Turn {
        flip: false,
        quarters: 0,
    };
    pub const RIGHT: Turn = Turn {
        flip: false,
        quarters: 1,
    };
    pub const LEFT: Turn = Turn {
        flip: false,
        quarters: 3,
    };
    /// Mirrored left to right.
    pub const MIRROR: Turn = Turn {
        flip: true,
        quarters: 0,
    };
    /// Mirrored top to bottom.
    pub const UPSIDE_DOWN: Turn = Turn {
        flip: true,
        quarters: 2,
    };

    /// This, then `after`.
    pub fn then(self, after: Turn) -> Turn {
        // A mirror turns the other way the turns before it: M R = R⁻¹ M.
        let quarters = if after.flip {
            (after.quarters + 4 - self.quarters) % 4
        } else {
            (after.quarters + self.quarters) % 4
        };
        Turn {
            flip: self.flip != after.flip,
            quarters,
        }
    }

    /// What undoes it.
    pub fn inverse(self) -> Turn {
        if self.flip {
            self
        } else {
            Turn {
                flip: false,
                quarters: (4 - self.quarters) % 4,
            }
        }
    }

    /// Whether width and height trade places.
    pub fn swaps(self) -> bool {
        self.quarters % 2 == 1
    }

    /// The size of a picture of `width` × `height` after it.
    pub fn size(self, width: u32, height: u32) -> (u32, u32) {
        if self.swaps() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Where `area` of a picture of `width` × `height` goes.
    pub fn area(self, area: Area, width: u32, height: u32) -> Area {
        let (mut x, mut y, mut w, mut h) = (area.x, area.y, area.width, area.height);
        let (mut width, mut height) = (width, height);
        if self.flip {
            x = width - x - w;
        }
        for _ in 0..self.quarters {
            // A quarter clockwise: (x, y) goes to (height - y, x).
            (x, y, w, h) = (height - y - h, x, h, w);
            (width, height) = (height, width);
        }
        Area {
            x,
            y,
            width: w,
            height: h,
        }
    }

    /// `picture`, turned.
    pub fn apply(self, picture: &DynamicImage) -> DynamicImage {
        let mut out = if self.flip {
            picture.fliph()
        } else {
            picture.clone()
        };
        out = match self.quarters {
            1 => out.rotate90(),
            2 => out.rotate180(),
            3 => out.rotate270(),
            _ => out,
        };
        out
    }

    /// As EXIF says it: what to do to the stored picture to show it.
    pub fn from_orientation(orientation: Orientation) -> Turn {
        let turn = |flip, quarters| Turn { flip, quarters };
        match orientation {
            Orientation::NoTransforms => turn(false, 0),
            Orientation::FlipHorizontal => turn(true, 0),
            Orientation::Rotate180 => turn(false, 2),
            Orientation::FlipVertical => turn(true, 2),
            // Turned, then mirrored: M R = R⁻¹ M.
            Orientation::Rotate90FlipH => turn(true, 3),
            Orientation::Rotate90 => turn(false, 1),
            Orientation::Rotate270FlipH => turn(true, 1),
            Orientation::Rotate270 => turn(false, 3),
        }
    }

    pub fn to_orientation(self) -> Orientation {
        match (self.flip, self.quarters) {
            (false, 0) => Orientation::NoTransforms,
            (true, 0) => Orientation::FlipHorizontal,
            (false, 2) => Orientation::Rotate180,
            (true, 2) => Orientation::FlipVertical,
            (true, 3) => Orientation::Rotate90FlipH,
            (false, 1) => Orientation::Rotate90,
            (true, 1) => Orientation::Rotate270FlipH,
            _ => Orientation::Rotate270,
        }
    }
}
