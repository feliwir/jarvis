//! Pictures as tiles, for any program that shows a few of many: a
//! person's photos in Contacts, their face as their picture, the photos
//! the assistant found.
//!
//! - [`Thumbnails`] makes the small square copies ([`Key`]: a picture, or
//!   a part of it like a face, at a size, square, rounded or round) on
//!   threads of its own, the last asked for first, and keeps them, in
//!   memory and under `~/.cache/gallery`. Pictures it reads itself (JPEG,
//!   PNG, GIF, WebP, TIFF, BMP); any other file is made by a program that
//!   says it makes thumbnails of its kind (see `appinfo::thumbnailers`). A program asks for them in its
//!   `view` and calls [`Thumbnails::tick`] in its `tick`; until a copy is
//!   made, a placeholder shows.
//! - [`thumbnail`] shows one; [`gallery`] shows many in a grid, as wide
//!   as there is room, pressing one sending a message; [`grid`] lays out
//!   any tiles so.

mod thumbs;
mod widgets;

pub use thumbs::{Key, Shape, Thumb, Thumbnails};

pub use widgets::{Gallery, gallery, grid, thumbnail, thumbnail_or};

#[cfg(test)]
mod tests;
