//! An in-memory file system tree.
//!
//! Plain data structure, no I/O: the file system server wraps it and
//! decides who may reach which part. Paths are relative to a starting
//! directory and may not contain `..`, so whoever is handed a directory
//! cannot climb out of it.
#![no_std]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub type NodeId = usize;

/// Largest file size, to keep one client from taking all memory at once.
pub const MAX_FILE_SIZE: usize = 64 * 1024 * 1024;
pub const MAX_NAME: usize = 255;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NotFound,
    Exists,
    NotDirectory,
    IsDirectory,
    NotEmpty,
    /// Empty where a name is needed, a name too long, or `..`.
    InvalidPath,
    TooLarge,
    /// The operation would move a directory into itself, or remove the
    /// root.
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub kind: Kind,
    pub size: u64,
    /// Permission bits.
    pub mode: u32,
    /// Names leading to the node (for a directory, 1).
    pub links: u32,
    /// [`Tmpfs::now`] at the last change of content.
    pub modified: u64,
    /// The owner, and the group.
    pub uid: u32,
    pub gid: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OpenFlags {
    /// Create the file if it does not exist.
    pub create: bool,
    /// With `create`: fail if it exists.
    pub exclusive: bool,
    /// Cut an existing file to length 0.
    pub truncate: bool,
    /// Fail unless it is a directory.
    pub directory: bool,
    /// Permission bits of a file this creates.
    pub mode: u32,
}

/// Permission bits of new files and directories unless said otherwise.
pub const DEFAULT_FILE_MODE: u32 = 0o644;
pub const DEFAULT_DIR_MODE: u32 = 0o755;

enum Content {
    File(Vec<u8>),
    Directory {
        entries: BTreeMap<String, NodeId>,
        parent: NodeId,
    },
}

struct Node {
    content: Content,
    /// Names in directories that lead here.
    links: u32,
    /// Handles open on it. A node with no links stays while it is open.
    opens: u32,
    mode: u32,
    modified: u64,
    uid: u32,
    gid: u32,
}

pub struct Tmpfs {
    nodes: Vec<Option<Node>>,
    free: Vec<NodeId>,
    /// The time to record for changes, in seconds; the owner keeps it
    /// current.
    pub now: u64,
}

impl Default for Tmpfs {
    fn default() -> Self {
        Self::new()
    }
}

/// The components of `path`, without empty ones and `.`.
fn components(path: &str) -> Result<Vec<&str>, Error> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(Error::InvalidPath),
            name if name.len() > MAX_NAME || name.contains('\0') => return Err(Error::InvalidPath),
            name => parts.push(name),
        }
    }
    Ok(parts)
}

impl Tmpfs {
    pub const ROOT: NodeId = 0;

    pub fn new() -> Self {
        let root = Node {
            content: Content::Directory {
                entries: BTreeMap::new(),
                parent: Self::ROOT,
            },
            // Nothing can unlink the root; it counts as linked once.
            links: 1,
            opens: 0,
            mode: DEFAULT_DIR_MODE,
            modified: 0,
            uid: 0,
            gid: 0,
        };
        Self {
            nodes: alloc::vec![Some(root)],
            free: Vec::new(),
            now: 0,
        }
    }

    fn node(&self, id: NodeId) -> &Node {
        self.nodes[id].as_ref().expect("live node")
    }

    fn node_mut(&mut self, id: NodeId) -> &mut Node {
        self.nodes[id].as_mut().expect("live node")
    }

    fn entries(&self, id: NodeId) -> Result<&BTreeMap<String, NodeId>, Error> {
        match &self.node(id).content {
            Content::Directory { entries, .. } => Ok(entries),
            Content::File(_) => Err(Error::NotDirectory),
        }
    }

    fn entries_mut(&mut self, id: NodeId) -> Result<&mut BTreeMap<String, NodeId>, Error> {
        match &mut self.node_mut(id).content {
            Content::Directory { entries, .. } => Ok(entries),
            Content::File(_) => Err(Error::NotDirectory),
        }
    }

    fn add(&mut self, content: Content, mode: u32) -> NodeId {
        let node = Node {
            content,
            links: 1,
            opens: 0,
            mode,
            modified: self.now,
            // Root's until the owner says otherwise (`set_owner`).
            uid: 0,
            gid: 0,
        };
        match self.free.pop() {
            Some(id) => {
                self.nodes[id] = Some(node);
                id
            }
            None => {
                self.nodes.push(Some(node));
                self.nodes.len() - 1
            }
        }
    }

    /// Frees a node nothing leads to and nothing holds open.
    fn release_if_unused(&mut self, id: NodeId) {
        let node = self.node(id);
        if node.links == 0 && node.opens == 0 {
            self.nodes[id] = None;
            self.free.push(id);
        }
    }

    /// The node `path` names, starting from `base`.
    pub fn lookup(&self, base: NodeId, path: &str) -> Result<NodeId, Error> {
        let mut current = base;
        for name in components(path)? {
            current = *self.entries(current)?.get(name).ok_or(Error::NotFound)?;
        }
        Ok(current)
    }

    /// The directory holding the last component of `path`, and that name.
    fn parent<'p>(&self, base: NodeId, path: &'p str) -> Result<(NodeId, &'p str), Error> {
        let parts = components(path)?;
        let (&name, ancestors) = parts.split_last().ok_or(Error::InvalidPath)?;
        let mut current = base;
        for ancestor in ancestors {
            current = *self
                .entries(current)?
                .get(*ancestor)
                .ok_or(Error::NotFound)?;
        }
        self.entries(current)?;
        Ok((current, name))
    }

    /// Opens `path`, creating a file if `flags` say so. Every successful
    /// open must be matched by a [`close`](Self::close).
    pub fn open(&mut self, base: NodeId, path: &str, flags: OpenFlags) -> Result<NodeId, Error> {
        let id = match self.lookup(base, path) {
            Ok(_) if flags.create && flags.exclusive => return Err(Error::Exists),
            Ok(id) => id,
            Err(Error::NotFound) if flags.create && !flags.directory => {
                let (parent, name) = self.parent(base, path)?;
                let id = self.add(Content::File(Vec::new()), flags.mode & 0o7777);
                self.entries_mut(parent)?.insert(name.to_string(), id);
                id
            }
            Err(error) => return Err(error),
        };
        let now = self.now;
        let node = self.node_mut(id);
        match &mut node.content {
            Content::Directory { .. } if flags.truncate => return Err(Error::IsDirectory),
            Content::File(_) if flags.directory => return Err(Error::NotDirectory),
            Content::File(data) if flags.truncate => {
                data.clear();
                node.modified = now;
            }
            _ => {}
        }
        node.opens += 1;
        Ok(id)
    }

    /// Takes another handle on an open node.
    pub fn reopen(&mut self, id: NodeId) {
        self.node_mut(id).opens += 1;
    }

    pub fn close(&mut self, id: NodeId) {
        let node = self.node_mut(id);
        node.opens = node.opens.saturating_sub(1);
        self.release_if_unused(id);
    }

    pub fn stat(&self, id: NodeId) -> Stat {
        let node = self.node(id);
        let (kind, size) = match &node.content {
            Content::File(data) => (Kind::File, data.len() as u64),
            Content::Directory { entries, .. } => (Kind::Directory, entries.len() as u64),
        };
        Stat {
            kind,
            size,
            mode: node.mode,
            links: node.links,
            modified: node.modified,
            uid: node.uid,
            gid: node.gid,
        }
    }

    /// Gives the node to user `uid` and group `gid`; `None` keeps one.
    pub fn set_owner(&mut self, id: NodeId, uid: Option<u32>, gid: Option<u32>) {
        let node = self.node_mut(id);
        if let Some(uid) = uid {
            node.uid = uid;
        }
        if let Some(gid) = gid {
            node.gid = gid;
        }
    }

    pub fn set_mode(&mut self, id: NodeId, mode: u32) {
        self.node_mut(id).mode = mode & 0o7777;
    }

    pub fn set_modified(&mut self, id: NodeId, seconds: u64) {
        self.node_mut(id).modified = seconds;
    }

    /// Copies from `offset` into `buffer`. Returns how much; 0 at the end.
    pub fn read(&self, id: NodeId, offset: u64, buffer: &mut [u8]) -> Result<usize, Error> {
        let Content::File(data) = &self.node(id).content else {
            return Err(Error::IsDirectory);
        };
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        let len = buffer.len().min(data.len() - start);
        buffer[..len].copy_from_slice(&data[start..start + len]);
        Ok(len)
    }

    /// Writes `bytes` at `offset`, filling any gap with zeros.
    pub fn write(&mut self, id: NodeId, offset: u64, bytes: &[u8]) -> Result<usize, Error> {
        let now = self.now;
        let node = self.node_mut(id);
        let Content::File(data) = &mut node.content else {
            return Err(Error::IsDirectory);
        };
        let start = usize::try_from(offset).map_err(|_| Error::TooLarge)?;
        let end = start
            .checked_add(bytes.len())
            .filter(|&end| end <= MAX_FILE_SIZE)
            .ok_or(Error::TooLarge)?;
        if end > data.len() {
            data.try_reserve(end - data.len())
                .map_err(|_| Error::TooLarge)?;
            data.resize(end, 0);
        }
        data[start..end].copy_from_slice(bytes);
        node.modified = now;
        Ok(bytes.len())
    }

    pub fn truncate(&mut self, id: NodeId, size: u64) -> Result<(), Error> {
        let now = self.now;
        let node = self.node_mut(id);
        node.modified = now;
        let Content::File(data) = &mut node.content else {
            return Err(Error::IsDirectory);
        };
        let size = usize::try_from(size)
            .ok()
            .filter(|&size| size <= MAX_FILE_SIZE)
            .ok_or(Error::TooLarge)?;
        data.resize(size, 0);
        Ok(())
    }

    /// The `index`-th entry of a directory, in name order, or `None` past
    /// the last.
    pub fn read_dir(&self, id: NodeId, index: usize) -> Result<Option<(&str, Kind)>, Error> {
        Ok(self
            .entries(id)?
            .iter()
            .nth(index)
            .map(|(name, &child)| (name.as_str(), self.stat(child).kind)))
    }

    pub fn mkdir(&mut self, base: NodeId, path: &str) -> Result<NodeId, Error> {
        let (parent, name) = self.parent(base, path)?;
        if self.entries(parent)?.contains_key(name) {
            return Err(Error::Exists);
        }
        let id = self.add(
            Content::Directory {
                entries: BTreeMap::new(),
                parent,
            },
            DEFAULT_DIR_MODE,
        );
        self.entries_mut(parent)?.insert(name.to_string(), id);
        Ok(id)
    }

    /// Removes a name: a file, or an empty directory.
    pub fn unlink(&mut self, base: NodeId, path: &str) -> Result<(), Error> {
        let (parent, name) = self.parent(base, path)?;
        let id = *self.entries(parent)?.get(name).ok_or(Error::NotFound)?;
        if let Content::Directory { entries, .. } = &self.node(id).content
            && !entries.is_empty()
        {
            return Err(Error::NotEmpty);
        }
        self.entries_mut(parent)?.remove(name);
        self.node_mut(id).links -= 1;
        self.release_if_unused(id);
        Ok(())
    }

    /// Makes `to` a second name for the file at `from`.
    pub fn link(&mut self, base: NodeId, from: &str, to: &str) -> Result<(), Error> {
        let id = self.lookup(base, from)?;
        if self.stat(id).kind == Kind::Directory {
            return Err(Error::IsDirectory);
        }
        let (parent, name) = self.parent(base, to)?;
        if self.entries(parent)?.contains_key(name) {
            return Err(Error::Exists);
        }
        self.entries_mut(parent)?.insert(name.to_string(), id);
        self.node_mut(id).links += 1;
        Ok(())
    }

    /// Moves `from` to `to`, replacing a file there.
    pub fn rename(&mut self, base: NodeId, from: &str, to: &str) -> Result<(), Error> {
        let (from_parent, from_name) = self.parent(base, from)?;
        let id = *self
            .entries(from_parent)?
            .get(from_name)
            .ok_or(Error::NotFound)?;
        let (to_parent, to_name) = self.parent(base, to)?;
        if let Content::Directory { .. } = self.node(id).content {
            // A directory cannot move into itself or below.
            let mut ancestor = to_parent;
            loop {
                if ancestor == id {
                    return Err(Error::Busy);
                }
                match self.node(ancestor).content {
                    Content::Directory { parent, .. } if ancestor != Self::ROOT => {
                        ancestor = parent
                    }
                    _ => break,
                }
            }
        }
        if from_parent == to_parent && from_name == to_name {
            return Ok(());
        }
        let replaced = self.entries(to_parent)?.get(to_name).copied();
        if let Some(old) = replaced {
            if self.stat(old).kind == Kind::Directory {
                return Err(Error::IsDirectory);
            }
            self.node_mut(old).links -= 1;
        }
        self.entries_mut(from_parent)?.remove(from_name);
        self.entries_mut(to_parent)?.insert(to_name.to_string(), id);
        if let Content::Directory { parent, .. } = &mut self.node_mut(id).content {
            *parent = to_parent;
        }
        if let Some(old) = replaced {
            self.release_if_unused(old);
        }
        Ok(())
    }

    /// Nodes in use, for tests and accounting.
    pub fn live_nodes(&self) -> usize {
        self.nodes.iter().filter(|node| node.is_some()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: NodeId = Tmpfs::ROOT;
    const CREATE: OpenFlags = OpenFlags {
        create: true,
        exclusive: false,
        truncate: false,
        directory: false,
        mode: DEFAULT_FILE_MODE,
    };

    fn read_all(fs: &Tmpfs, id: NodeId) -> Vec<u8> {
        let mut buffer = alloc::vec![0; fs.stat(id).size as usize];
        let n = fs.read(id, 0, &mut buffer).unwrap();
        buffer.truncate(n);
        buffer
    }

    #[test]
    fn links_modes_and_times() {
        let mut fs = Tmpfs::new();
        fs.now = 100;
        let id = fs.open(ROOT, "a", CREATE).unwrap();
        fs.close(id);
        fs.link(ROOT, "a", "b").unwrap();
        assert_eq!(fs.lookup(ROOT, "b"), Ok(id));
        assert_eq!(fs.stat(id).links, 2);
        assert_eq!(fs.stat(id).mode, DEFAULT_FILE_MODE);
        assert_eq!(fs.link(ROOT, "a", "b"), Err(Error::Exists));
        fs.unlink(ROOT, "a").unwrap();
        assert_eq!(fs.stat(id).links, 1);
        fs.now = 200;
        fs.write(id, 0, b"x").unwrap();
        assert_eq!(fs.stat(id).modified, 200);
        fs.set_mode(id, 0o100755);
        assert_eq!(fs.stat(id).mode, 0o755);
        fs.mkdir(ROOT, "d").unwrap();
        assert_eq!(fs.link(ROOT, "d", "e"), Err(Error::IsDirectory));
    }

    #[test]
    fn create_write_read() {
        let mut fs = Tmpfs::new();
        fs.mkdir(ROOT, "etc").unwrap();
        let file = fs.open(ROOT, "/etc/motd", CREATE).unwrap();
        assert_eq!(fs.write(file, 0, b"hello"), Ok(5));
        assert_eq!(fs.write(file, 8, b"!"), Ok(1));
        assert_eq!(read_all(&fs, file), b"hello\0\0\0!");
        let mut tail = [0u8; 4];
        assert_eq!(fs.read(file, 7, &mut tail), Ok(2));
        assert_eq!(fs.read(file, 100, &mut tail), Ok(0));
        assert_eq!(fs.lookup(ROOT, "etc/./motd"), Ok(file));
    }

    #[test]
    fn paths_cannot_climb_out() {
        let mut fs = Tmpfs::new();
        let home = fs.mkdir(ROOT, "home").unwrap();
        fs.open(ROOT, "secret", CREATE).unwrap();
        assert_eq!(fs.lookup(home, "../secret"), Err(Error::InvalidPath));
        assert_eq!(fs.lookup(home, "/secret"), Err(Error::NotFound));
        assert_eq!(
            fs.open(home, "a/../../secret", OpenFlags::default()),
            Err(Error::InvalidPath)
        );
    }

    #[test]
    fn open_flags() {
        let mut fs = Tmpfs::new();
        assert_eq!(
            fs.open(ROOT, "missing", OpenFlags::default()),
            Err(Error::NotFound)
        );
        let file = fs.open(ROOT, "f", CREATE).unwrap();
        fs.write(file, 0, b"data").unwrap();
        let exclusive = OpenFlags {
            exclusive: true,
            ..CREATE
        };
        assert_eq!(fs.open(ROOT, "f", exclusive), Err(Error::Exists));
        let truncate = OpenFlags {
            truncate: true,
            ..OpenFlags::default()
        };
        let again = fs.open(ROOT, "f", truncate).unwrap();
        assert_eq!(fs.stat(again).size, 0);
        let directory = OpenFlags {
            directory: true,
            ..OpenFlags::default()
        };
        assert_eq!(fs.open(ROOT, "f", directory), Err(Error::NotDirectory));
        assert_eq!(fs.open(ROOT, "f/x", CREATE), Err(Error::NotDirectory));
        assert_eq!(fs.open(ROOT, "", truncate), Err(Error::IsDirectory));
    }

    #[test]
    fn unlinked_files_live_while_open() {
        let mut fs = Tmpfs::new();
        let file = fs.open(ROOT, "tmp", CREATE).unwrap();
        fs.write(file, 0, b"still here").unwrap();
        let before = fs.live_nodes();
        fs.unlink(ROOT, "tmp").unwrap();
        assert_eq!(fs.lookup(ROOT, "tmp"), Err(Error::NotFound));
        assert_eq!(read_all(&fs, file), b"still here");
        fs.close(file);
        assert_eq!(fs.live_nodes(), before - 1);
    }

    #[test]
    fn directories() {
        let mut fs = Tmpfs::new();
        fs.mkdir(ROOT, "a").unwrap();
        assert_eq!(fs.mkdir(ROOT, "a"), Err(Error::Exists));
        assert_eq!(fs.mkdir(ROOT, "x/y"), Err(Error::NotFound));
        fs.mkdir(ROOT, "a/b").unwrap();
        fs.open(ROOT, "a/z", CREATE).unwrap();
        let a = fs.lookup(ROOT, "a").unwrap();
        assert_eq!(fs.read_dir(a, 0), Ok(Some(("b", Kind::Directory))));
        assert_eq!(fs.read_dir(a, 1), Ok(Some(("z", Kind::File))));
        assert_eq!(fs.read_dir(a, 2), Ok(None));
        assert_eq!(fs.unlink(ROOT, "a"), Err(Error::NotEmpty));
        assert_eq!(fs.unlink(ROOT, ""), Err(Error::InvalidPath));
    }

    #[test]
    fn rename_moves_and_replaces() {
        let mut fs = Tmpfs::new();
        fs.mkdir(ROOT, "d").unwrap();
        let old = fs.open(ROOT, "old", CREATE).unwrap();
        fs.write(old, 0, b"1").unwrap();
        fs.close(old);
        let target = fs.open(ROOT, "d/new", CREATE).unwrap();
        fs.close(target);
        let before = fs.live_nodes();
        fs.rename(ROOT, "old", "d/new").unwrap();
        assert_eq!(fs.lookup(ROOT, "old"), Err(Error::NotFound));
        let moved = fs.lookup(ROOT, "d/new").unwrap();
        assert_eq!(read_all(&fs, moved), b"1");
        // The replaced file is gone.
        assert_eq!(fs.live_nodes(), before - 1);
    }

    #[test]
    fn directories_cannot_move_into_themselves() {
        let mut fs = Tmpfs::new();
        fs.mkdir(ROOT, "a").unwrap();
        fs.mkdir(ROOT, "a/b").unwrap();
        assert_eq!(fs.rename(ROOT, "a", "a/b/c"), Err(Error::Busy));
        assert_eq!(fs.rename(ROOT, "a", "a/c"), Err(Error::Busy));
        fs.rename(ROOT, "a/b", "b").unwrap();
        assert!(fs.lookup(ROOT, "b").is_ok());
    }

    #[test]
    fn sizes_are_bounded() {
        let mut fs = Tmpfs::new();
        let file = fs.open(ROOT, "big", CREATE).unwrap();
        assert_eq!(
            fs.write(file, MAX_FILE_SIZE as u64, b"x"),
            Err(Error::TooLarge)
        );
        assert_eq!(fs.write(file, u64::MAX, b"x"), Err(Error::TooLarge));
        assert_eq!(fs.truncate(file, u64::MAX), Err(Error::TooLarge));
        let long = "n".repeat(MAX_NAME + 1);
        assert_eq!(fs.open(ROOT, &long, CREATE), Err(Error::InvalidPath));
    }
}
