//! Subsurfaces (`wl_subcompositor`, `wl_subsurface`): surfaces a program
//! places over or under another surface of its own, which move with it,
//! such as a video in a player's window.
//!
//! As the protocol has it: a subsurface's position and its place in its
//! parent's stack change with the parent's next commit. A *synchronized*
//! subsurface (the default) keeps what it commits until its parent's next
//! commit applies it, so the two change together; a desynchronized one
//! shows each commit at once. A subsurface is shown while it has a
//! picture and its parent is shown, wherever it is, even outside its
//! parent. It is not clipped to it.

use std::collections::HashMap;

use gfx::{Canvas, Image, Point, Rect, Size};
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::protocol::{wl_buffer, wl_subcompositor, wl_subsurface, wl_surface};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::Desktop;
use crate::clients::{Shown, read_buffer};

/// A surface with the subsurface role.
pub struct Sub {
    pub surface: wl_surface::WlSurface,
    pub parent: ObjectId,
    /// Its top left corner in its parent, as last applied.
    pub position: Point,
    /// From `set_position`, for the parent's next commit.
    next_position: Option<Point>,
    pub image: Option<Image>,
    /// How its picture is shown, as it last said.
    pub shown: Shown,
    /// Commits wait for the parent's (on its own account; an ancestor
    /// can make it so too, see [`Subsurfaces::synchronized`]).
    sync: bool,
    /// What it committed while synchronized: a new picture (`None`
    /// inside: none, so not shown), for its parent's next commit.
    cached: Option<Option<Option<Image>>>,
}

impl Sub {
    /// Its size in units, if it has a picture.
    pub fn size(&self) -> Option<Size> {
        self.image
            .as_ref()
            .map(|image| self.shown.size(image.size()))
    }
}

/// The order of a surface and its subsurfaces, back to front, the
/// surface itself among them.
#[derive(Default)]
pub struct Stack {
    pub current: Vec<ObjectId>,
    /// Changed by `place_above` and `place_below`, and by new
    /// subsurfaces; applied with the parent's next commit.
    pending: Vec<ObjectId>,
}

#[derive(Default)]
pub struct Subsurfaces {
    pub subs: Vec<Sub>,
    /// By parent surface; only for surfaces that have subsurfaces.
    pub stacks: HashMap<ObjectId, Stack>,
}

impl Subsurfaces {
    pub fn get(&self, id: &ObjectId) -> Option<&Sub> {
        self.subs.iter().find(|sub| &sub.surface.id() == id)
    }

    fn get_mut(&mut self, id: &ObjectId) -> Option<&mut Sub> {
        self.subs.iter_mut().find(|sub| &sub.surface.id() == id)
    }

    /// Whether `id`'s commits wait for its parent's: it is synchronized,
    /// or a subsurface it is in is.
    pub fn synchronized(&self, id: &ObjectId) -> bool {
        let mut at = id;
        while let Some(sub) = self.get(at) {
            if sub.sync {
                return true;
            }
            at = &sub.parent;
        }
        false
    }

    /// Whether `id` is `ancestor` or inside it.
    fn within(&self, id: &ObjectId, ancestor: &ObjectId) -> bool {
        let mut at = id;
        loop {
            if at == ancestor {
                return true;
            }
            match self.get(at) {
                Some(sub) => at = &sub.parent,
                None => return false,
            }
        }
    }

    /// The subsurfaces whose parent is `parent`.
    fn children(&self, parent: &ObjectId) -> Vec<ObjectId> {
        self.subs
            .iter()
            .filter(|sub| &sub.parent == parent)
            .map(|sub| sub.surface.id())
            .collect()
    }

    /// Forgets the role of `id`: it is no longer shown with its parent.
    /// Its own subsurfaces stay, unshown, until it is a subsurface again
    /// or they are destroyed.
    fn remove(&mut self, id: &ObjectId) {
        let Some(index) = self.subs.iter().position(|sub| &sub.surface.id() == id) else {
            return;
        };
        let sub = self.subs.remove(index);
        if let Some(stack) = self.stacks.get_mut(&sub.parent) {
            stack.current.retain(|entry| entry != id);
            stack.pending.retain(|entry| entry != id);
            if stack.pending.len() <= 1 && stack.current.len() <= 1 {
                self.stacks.remove(&sub.parent);
            }
        }
    }
}

/// Draws `id` (whose own picture is `own`, shown at that size in units)
/// with its subsurfaces, its top left corner at `origin`.
pub fn draw(
    canvas: &mut Canvas,
    subs: &Subsurfaces,
    id: &ObjectId,
    own: Option<(&Image, Size)>,
    origin: Point,
) {
    let own = |canvas: &mut Canvas| {
        if let Some((image, size)) = own {
            canvas.image_in(image, Rect::from_origin_size(origin, size));
        }
    };
    let Some(stack) = subs.stacks.get(id) else {
        own(canvas);
        return;
    };
    for entry in &stack.current {
        if entry == id {
            own(canvas);
        } else if let Some(sub) = subs.get(entry)
            && let Some(image) = &sub.image
        {
            draw(
                canvas,
                subs,
                entry,
                Some((image, sub.shown.size(image.size()))),
                origin + sub.position.to_vec2(),
            );
        }
    }
}

/// The topmost surface of `id` and its subsurfaces under `at`, given
/// that `id`'s top left corner is at `origin` and it is `size` large.
pub fn surface_at(
    subs: &Subsurfaces,
    surface: &wl_surface::WlSurface,
    size: Size,
    origin: Point,
    at: Point,
) -> Option<wl_surface::WlSurface> {
    let id = surface.id();
    let own = || Rect::from_origin_size(origin, size).contains(at);
    let Some(stack) = subs.stacks.get(&id) else {
        return own().then(|| surface.clone());
    };
    for entry in stack.current.iter().rev() {
        if entry == &id {
            if own() {
                return Some(surface.clone());
            }
        } else if let Some(sub) = subs.get(entry)
            && let Some(size) = sub.size()
            && let Some(found) = surface_at(
                subs,
                &sub.surface,
                size,
                origin + sub.position.to_vec2(),
                at,
            )
        {
            return Some(found);
        }
    }
    None
}

impl Desktop {
    /// Where `id`'s top left corner is on the screen, if it is shown: a
    /// window, or a subsurface with a picture in a shown surface.
    pub fn origin(&self, id: &ObjectId) -> Option<Point> {
        if let Some(window) = self.windows.iter().find(|w| &w.surface.id() == id) {
            return window.mapped.then_some(window.position);
        }
        let sub = self.subsurfaces.get(id)?;
        sub.image.as_ref()?;
        Some(self.origin(&sub.parent)? + sub.position.to_vec2())
    }

    /// Where `id` is on the screen, if it is shown.
    fn shown_rect(&self, id: &ObjectId) -> Option<Rect> {
        let origin = self.origin(id)?;
        let size = match self.windows.iter().find(|w| &w.surface.id() == id) {
            Some(window) => window.size()?,
            None => self.subsurfaces.get(id)?.size()?,
        };
        Some(Rect::from_origin_size(origin, size))
    }

    /// The box around `id` and its subsurfaces as shown.
    pub fn tree_bounds(&self, id: &ObjectId) -> Option<Rect> {
        let mut bounds = self.shown_rect(id);
        for child in self.subsurfaces.children(id) {
            if let Some(rect) = self.tree_bounds(&child) {
                bounds = Some(bounds.map_or(rect, |b| b.union(rect)));
            }
        }
        bounds
    }

    fn damage_tree(&mut self, id: &ObjectId) {
        if let Some(rect) = self.tree_bounds(id) {
            self.damage(rect);
        }
    }

    /// A subsurface committed: kept for its parent's commit if it is
    /// synchronized, shown at once if not. `false` if `surface` is no
    /// subsurface.
    pub fn commit_subsurface(
        &mut self,
        surface: &wl_surface::WlSurface,
        buffer: Option<Option<wl_buffer::WlBuffer>>,
        damage: Option<Rect>,
        shown: Shown,
    ) -> bool {
        let id = surface.id();
        let Some(sub) = self.subsurfaces.get_mut(&id) else {
            return false;
        };
        // Where it was, before it is shown another way.
        let was = sub.shown;
        let resized = was != shown;
        if resized {
            self.damage_tree(&id);
            self.subsurfaces.get_mut(&id).unwrap().shown = shown;
        }
        if self.subsurfaces.synchronized(&id) {
            if let Some(buffer) = buffer {
                // Read now, so the buffer goes back to the client at once.
                let image = buffer.as_ref().and_then(|b| read_buffer(b, None));
                if let Some(buffer) = &buffer {
                    buffer.release();
                }
                self.subsurfaces.get_mut(&id).unwrap().cached = Some(Some(image));
            } else {
                let sub = self.subsurfaces.get_mut(&id).unwrap();
                sub.cached.get_or_insert(None);
            }
            return true;
        }
        // Desynchronized: what was kept, and this commit over it.
        let cached = self.subsurfaces.get_mut(&id).unwrap().cached.take();
        let image = match buffer {
            Some(buffer) => {
                let sub = self.subsurfaces.get_mut(&id).unwrap();
                // Only the damage is read, into the picture shown, unless
                // a kept picture is to be shown first.
                let kept = match cached {
                    Some(Some(_)) => None,
                    _ => sub.image.take().zip(damage),
                };
                let image = buffer.as_ref().and_then(|b| read_buffer(b, kept));
                if let Some(buffer) = &buffer {
                    buffer.release();
                }
                Some(image)
            }
            None => cached.flatten(),
        };
        let before = self.tree_bounds(&id);
        if let Some(image) = image {
            self.subsurfaces.get_mut(&id).unwrap().image = image;
        }
        let after = self.tree_bounds(&id);
        let pixels = self
            .subsurfaces
            .get(&id)
            .and_then(|sub| sub.image.as_ref())
            .map_or(Size::ZERO, Image::size);
        match (before, after, damage) {
            // Same place and size: only what the client changed.
            (Some(before), Some(after), Some(damage))
                if before == after && !resized && self.subsurfaces.children(&id).is_empty() =>
            {
                let changed = shown
                    .units(damage, pixels)
                    .inflate(1.0, 1.0)
                    .intersect(Rect::from_origin_size(Point::ORIGIN, after.size()));
                if !changed.is_zero_area() {
                    self.damage(changed + after.origin().to_vec2());
                }
            }
            _ => {
                for rect in before.into_iter().chain(after) {
                    self.damage(rect);
                }
            }
        }
        self.apply_children(&id);
        true
    }

    /// `parent` committed: what its subsurfaces waited for now shows,
    /// their new places and order.
    pub fn apply_children(&mut self, parent: &ObjectId) {
        if let Some(stack) = self.subsurfaces.stacks.get_mut(parent)
            && stack.pending != stack.current
        {
            stack.current = stack.pending.clone();
            self.damage_tree(parent);
        }
        for child in self.subsurfaces.children(parent) {
            let before = self.tree_bounds(&child);
            let sub = self.subsurfaces.get_mut(&child).unwrap();
            let moved = sub.next_position.take();
            if let Some(position) = moved {
                sub.position = position;
            }
            let cached = sub.cached.take();
            if let Some(Some(image)) = &cached {
                sub.image = image.clone();
            }
            if moved.is_some() || matches!(cached, Some(Some(_))) {
                for rect in before.into_iter().chain(self.tree_bounds(&child)) {
                    self.damage(rect);
                }
            }
            // Its own commit is applied now, so what waited for it too.
            if cached.is_some() {
                self.apply_children(&child);
            }
        }
    }

    /// `id` no longer has the subsurface role (or is gone).
    pub fn remove_subsurface(&mut self, id: &ObjectId) {
        if self.subsurfaces.get(id).is_none() {
            return;
        }
        self.damage_tree(id);
        self.subsurfaces.remove(id);
    }
}

impl GlobalDispatch<wl_subcompositor::WlSubcompositor, ()> for Desktop {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_subcompositor::WlSubcompositor>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wl_subcompositor::WlSubcompositor, ()> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        subcompositor: &wl_subcompositor::WlSubcompositor,
        request: wl_subcompositor::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let wl_subcompositor::Request::GetSubsurface {
            id,
            surface,
            parent,
        } = request
        else {
            return;
        };
        let (child, above) = (surface.id(), parent.id());
        if desktop.subsurfaces.get(&child).is_some()
            || desktop.windows.iter().any(|w| w.surface.id() == child)
        {
            subcompositor.post_error(
                wl_subcompositor::Error::BadSurface,
                "the surface already has a role",
            );
            return;
        }
        if desktop.subsurfaces.within(&above, &child) {
            subcompositor.post_error(
                wl_subcompositor::Error::BadParent,
                "a surface cannot be its own parent or inside itself",
            );
            return;
        }
        data_init.init(id, surface.clone());
        desktop.subsurfaces.subs.push(Sub {
            surface,
            parent: above.clone(),
            position: Point::ORIGIN,
            next_position: None,
            image: None,
            shown: Shown::default(),
            sync: true,
            cached: None,
        });
        // On top of its parent and siblings, once the parent commits.
        let stack = desktop
            .subsurfaces
            .stacks
            .entry(above.clone())
            .or_insert_with(|| Stack {
                current: vec![above.clone()],
                pending: vec![above.clone()],
            });
        stack.pending.push(child);
    }
}

impl Dispatch<wl_subsurface::WlSubsurface, wl_surface::WlSurface> for Desktop {
    fn request(
        desktop: &mut Self,
        _: &Client,
        subsurface: &wl_subsurface::WlSubsurface,
        request: wl_subsurface::Request,
        surface: &wl_surface::WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let id = surface.id();
        let Some(parent) = desktop.subsurfaces.get(&id).map(|sub| sub.parent.clone()) else {
            // Its surface is gone: nothing to change.
            return;
        };
        let above = matches!(request, wl_subsurface::Request::PlaceAbove { .. });
        match request {
            wl_subsurface::Request::SetPosition { x, y } => {
                desktop.subsurfaces.get_mut(&id).unwrap().next_position =
                    Some(Point::new(x as f64, y as f64));
            }
            wl_subsurface::Request::PlaceAbove { sibling }
            | wl_subsurface::Request::PlaceBelow { sibling } => {
                let sibling = sibling.id();
                let stack = desktop.subsurfaces.stacks.get_mut(&parent).unwrap();
                if sibling == id || !stack.pending.contains(&sibling) {
                    subsurface.post_error(
                        wl_subsurface::Error::BadSurface,
                        "not the parent or a sibling",
                    );
                    return;
                }
                stack.pending.retain(|entry| entry != &id);
                let at = stack.pending.iter().position(|e| e == &sibling).unwrap();
                stack.pending.insert(if above { at + 1 } else { at }, id);
            }
            wl_subsurface::Request::SetSync => {
                desktop.subsurfaces.get_mut(&id).unwrap().sync = true;
            }
            // What it kept goes out with its next commit.
            wl_subsurface::Request::SetDesync => {
                desktop.subsurfaces.get_mut(&id).unwrap().sync = false;
            }
            wl_subsurface::Request::Destroy => desktop.remove_subsurface(&id),
            _ => {}
        }
    }

    fn destroyed(
        desktop: &mut Self,
        _: ClientId,
        _: &wl_subsurface::WlSubsurface,
        surface: &wl_surface::WlSurface,
    ) {
        desktop.remove_subsurface(&surface.id());
    }
}
