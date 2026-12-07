//! What was done to the picture: turned and mirrored, then cropped. The
//! picture itself is left as it was read, and only changed when saved, so
//! an edit is a few numbers, undone by going back to the ones before.

use image::DynamicImage;

use crate::orient::{Area, Turn};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Edit {
    pub turn: Turn,
    /// What is kept, in the turned picture.
    pub crop: Option<Area>,
}

impl Edit {
    /// Whether it changes nothing.
    pub fn is_none(&self) -> bool {
        *self == Edit::default()
    }

    /// The size of the picture shown, for a source of `width` × `height`.
    pub fn size(&self, width: u32, height: u32) -> (u32, u32) {
        match self.crop {
            Some(crop) => (crop.width, crop.height),
            None => self.turn.size(width, height),
        }
    }

    /// Turned by `turn` after what it does already.
    pub fn turned(self, turn: Turn, width: u32, height: u32) -> Edit {
        let (turned_width, turned_height) = self.turn.size(width, height);
        Edit {
            turn: self.turn.then(turn),
            crop: self
                .crop
                .map(|crop| turn.area(crop, turned_width, turned_height)),
        }
    }

    /// Cropped to `area` of the picture as it shows now.
    pub fn cropped(self, area: Area, width: u32, height: u32) -> Edit {
        let (shown_width, shown_height) = self.size(width, height);
        let x = area.x.min(shown_width.saturating_sub(1));
        let y = area.y.min(shown_height.saturating_sub(1));
        let area = Area {
            x,
            y,
            width: area.width.clamp(1, shown_width - x),
            height: area.height.clamp(1, shown_height - y),
        };
        let offset = self.crop.map_or((0, 0), |crop| (crop.x, crop.y));
        let crop = Area {
            x: offset.0 + area.x,
            y: offset.1 + area.y,
            ..area
        };
        let (turned_width, turned_height) = self.turn.size(width, height);
        Edit {
            turn: self.turn,
            crop: (crop != Area::whole(turned_width, turned_height)).then_some(crop),
        }
    }

    /// The picture made from `source`.
    pub fn apply(&self, source: &DynamicImage) -> DynamicImage {
        let turned = self.turn.apply(source);
        match self.crop {
            Some(crop) => turned.crop_imm(crop.x, crop.y, crop.width, crop.height),
            None => turned,
        }
    }
}

/// The edits, to undo and redo.
#[derive(Clone, Debug, Default)]
pub struct History {
    states: Vec<Edit>,
    at: usize,
}

impl History {
    pub fn now(&self) -> Edit {
        self.states.get(self.at).copied().unwrap_or_default()
    }

    pub fn push(&mut self, edit: Edit) {
        if self.states.is_empty() {
            self.states.push(Edit::default());
        }
        if edit == self.now() {
            return;
        }
        self.states.truncate(self.at + 1);
        self.states.push(edit);
        self.at += 1;
    }

    pub fn can_undo(&self) -> bool {
        self.at > 0
    }

    pub fn can_redo(&self) -> bool {
        self.at + 1 < self.states.len()
    }

    pub fn undo(&mut self) {
        self.at = self.at.saturating_sub(1);
    }

    pub fn redo(&mut self) {
        if self.can_redo() {
            self.at += 1;
        }
    }
}
