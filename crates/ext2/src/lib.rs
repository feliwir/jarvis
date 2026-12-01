//! The ext2 file system, on any [`Device`].
//!
//! Plain logic, no I/O of its own: the ext2 server runs it over the disk
//! driver, the tests over a byte vector holding an image made by
//! `mke2fs`. Inodes are named by number, like nodes in `jarvis-tmpfs`;
//! walking paths and keeping files open is up to the caller.
//!
//! Supported: revision 1 file systems with the `filetype` feature, sparse
//! superblocks and large files, any block size; reading and writing files,
//! directories, hard links. Not supported, and refused when the file
//! system needs it: extents, journals, 64-bit block numbers, metadata
//! checksums, indexed directories (create images with
//! `-O ^dir_index`), compression. Symbolic links read as files.
#![no_std]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

pub type Inode = u32;

/// The root directory's inode.
pub const ROOT: Inode = 2;
pub const MAX_NAME: usize = 255;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The device failed.
    Io,
    /// Not an ext2 file system, or one using features this code lacks.
    Unsupported,
    /// The on-disk structures are inconsistent.
    Corrupt,
    NotFound,
    Exists,
    NotDirectory,
    IsDirectory,
    NotEmpty,
    /// An empty name, or one too long or with a `/` or NUL.
    InvalidName,
    /// No free blocks or inodes left.
    NoSpace,
    TooLarge,
}

/// Byte-addressed storage holding the file system.
pub trait Device {
    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), Error>;
    fn write(&mut self, offset: u64, data: &[u8]) -> Result<(), Error>;
}

impl Device for Vec<u8> {
    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), Error> {
        let start = usize::try_from(offset).map_err(|_| Error::Io)?;
        let source = self.get(start..start + buffer.len()).ok_or(Error::Io)?;
        buffer.copy_from_slice(source);
        Ok(())
    }

    fn write(&mut self, offset: u64, data: &[u8]) -> Result<(), Error> {
        let start = usize::try_from(offset).map_err(|_| Error::Io)?;
        let target = self.get_mut(start..start + data.len()).ok_or(Error::Io)?;
        target.copy_from_slice(data);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub kind: Kind,
    /// Permission bits.
    pub mode: u32,
    pub size: u64,
    pub links: u32,
    /// Seconds since 1970.
    pub modified: u64,
    /// The owner, and the group.
    pub uid: u32,
    pub gid: u32,
}

// File type bits of the inode mode.
const S_IFMT: u16 = 0xf000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;
const S_IFLNK: u16 = 0xa000;

// Directory entry file types (the `filetype` feature).
const FT_REG: u8 = 1;
const FT_DIR: u8 = 2;
const FT_SYMLINK: u8 = 7;

const MAGIC: u16 = 0xef53;
const INCOMPAT_FILETYPE: u32 = 0x2;
const RO_COMPAT_SPARSE_SUPER: u32 = 0x1;
const RO_COMPAT_LARGE_FILE: u32 = 0x2;
const COMPAT_DIR_INDEX: u32 = 0x20;
const INODE_INDEX_FLAG: u32 = 0x1000;

/// Little-endian field access in a byte buffer.
fn get16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn get32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn put16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// An inode as stored, kept as raw bytes so unknown fields survive.
#[derive(Clone)]
struct RawInode(Vec<u8>);

impl RawInode {
    fn mode(&self) -> u16 {
        get16(&self.0, 0)
    }
    fn set_mode(&mut self, mode: u16) {
        put16(&mut self.0, 0, mode);
    }
    fn size(&self) -> u64 {
        get32(&self.0, 4) as u64 | (get32(&self.0, 108) as u64) << 32
    }
    fn set_size(&mut self, size: u64) {
        put32(&mut self.0, 4, size as u32);
        put32(&mut self.0, 108, (size >> 32) as u32);
    }
    fn set_times(&mut self, now: u32) {
        put32(&mut self.0, 8, now); // access
        put32(&mut self.0, 12, now); // change
        put32(&mut self.0, 16, now); // modification
    }
    fn modified(&self) -> u32 {
        get32(&self.0, 16)
    }
    fn links(&self) -> u16 {
        get16(&self.0, 26)
    }
    /// Owner and group: the low halves in the original fields, the high
    /// halves where Linux keeps them (`osd2`).
    fn owner(&self) -> (u32, u32) {
        (
            get16(&self.0, 2) as u32 | (get16(&self.0, 120) as u32) << 16,
            get16(&self.0, 24) as u32 | (get16(&self.0, 122) as u32) << 16,
        )
    }
    fn set_owner(&mut self, uid: u32, gid: u32) {
        put16(&mut self.0, 2, uid as u16);
        put16(&mut self.0, 120, (uid >> 16) as u16);
        put16(&mut self.0, 24, gid as u16);
        put16(&mut self.0, 122, (gid >> 16) as u16);
    }
    fn set_links(&mut self, links: u16) {
        put16(&mut self.0, 26, links);
    }
    /// 512-byte sectors in use, as `i_blocks` counts them.
    fn sectors(&self) -> u32 {
        get32(&self.0, 28)
    }
    fn set_sectors(&mut self, sectors: u32) {
        put32(&mut self.0, 28, sectors);
    }
    fn flags(&self) -> u32 {
        get32(&self.0, 32)
    }
    fn set_flags(&mut self, flags: u32) {
        put32(&mut self.0, 32, flags);
    }
    /// Block pointer `index` (0-11 direct, 12 single, 13 double, 14
    /// triple indirect).
    fn block(&self, index: usize) -> u32 {
        get32(&self.0, 40 + index * 4)
    }
    fn set_block(&mut self, index: usize, block: u32) {
        put32(&mut self.0, 40 + index * 4, block);
    }
    fn kind(&self) -> Kind {
        match self.mode() & S_IFMT {
            S_IFREG => Kind::File,
            S_IFDIR => Kind::Directory,
            S_IFLNK => Kind::Symlink,
            _ => Kind::Other,
        }
    }
}

struct Group {
    block_bitmap: u32,
    inode_bitmap: u32,
    inode_table: u32,
    free_blocks: u16,
    free_inodes: u16,
    directories: u16,
}

pub struct Ext2<D: Device> {
    device: D,
    /// The superblock's 1024 bytes as stored.
    superblock: Vec<u8>,
    block_size: u64,
    blocks_per_group: u32,
    inodes_per_group: u32,
    inode_size: u64,
    first_data_block: u32,
    groups: Vec<Group>,
    /// Where the group descriptor table starts.
    descriptors_at: u64,
    /// The time to record for changes; the owner keeps it current.
    pub now: u32,
}

/// Where a file's block pointer for logical block `n` lives: a path of
/// indexes through the inode and the indirect blocks.
enum Path {
    Direct(usize),
    Indirect(usize, [u32; 3], usize),
}

impl<D: Device> Ext2<D> {
    /// Reads the superblock and group descriptors.
    pub fn open(mut device: D) -> Result<Self, Error> {
        let mut superblock = vec![0u8; 1024];
        device.read(1024, &mut superblock)?;
        if get16(&superblock, 56) != MAGIC {
            return Err(Error::Unsupported);
        }
        let revision = get32(&superblock, 76);
        let log_block_size = get32(&superblock, 24);
        if log_block_size > 6 {
            return Err(Error::Corrupt);
        }
        let block_size = 1024u64 << log_block_size;
        let (inode_size, incompat, ro_compat) = if revision >= 1 {
            (
                get16(&superblock, 88) as u64,
                get32(&superblock, 96),
                get32(&superblock, 100),
            )
        } else {
            (128, 0, 0)
        };
        if incompat & !INCOMPAT_FILETYPE != 0
            || ro_compat & !(RO_COMPAT_SPARSE_SUPER | RO_COMPAT_LARGE_FILE) != 0
            || get32(&superblock, 92) & COMPAT_DIR_INDEX != 0
        {
            return Err(Error::Unsupported);
        }
        if inode_size < 128 || !inode_size.is_power_of_two() || inode_size > block_size {
            return Err(Error::Corrupt);
        }
        let blocks_count = get32(&superblock, 4);
        let first_data_block = get32(&superblock, 20);
        let blocks_per_group = get32(&superblock, 32);
        let inodes_per_group = get32(&superblock, 40);
        if blocks_per_group == 0 || inodes_per_group == 0 {
            return Err(Error::Corrupt);
        }
        let count = (blocks_count - first_data_block).div_ceil(blocks_per_group) as usize;
        let descriptors_at = (first_data_block as u64 + 1) * block_size;
        let mut table = vec![0u8; count * 32];
        device.read(descriptors_at, &mut table)?;
        let groups = table
            .as_chunks::<32>()
            .0
            .iter()
            .map(|d| Group {
                block_bitmap: get32(d, 0),
                inode_bitmap: get32(d, 4),
                inode_table: get32(d, 8),
                free_blocks: get16(d, 12),
                free_inodes: get16(d, 14),
                directories: get16(d, 16),
            })
            .collect();
        Ok(Self {
            device,
            superblock,
            block_size,
            blocks_per_group,
            inodes_per_group,
            inode_size,
            first_data_block,
            groups,
            descriptors_at,
            now: 0,
        })
    }

    /// The device, for the caller to flush or close.
    pub fn device(&mut self) -> &mut D {
        &mut self.device
    }

    pub fn block_size(&self) -> u64 {
        self.block_size
    }

    /// Free blocks and inodes.
    pub fn free(&self) -> (u64, u64) {
        (
            get32(&self.superblock, 12) as u64,
            get32(&self.superblock, 16) as u64,
        )
    }

    // ---- blocks ----

    fn read_block(&mut self, block: u32, buffer: &mut [u8]) -> Result<(), Error> {
        self.device.read(block as u64 * self.block_size, buffer)
    }

    fn write_block(&mut self, block: u32, data: &[u8]) -> Result<(), Error> {
        self.device.write(block as u64 * self.block_size, data)
    }

    fn zero_block(&mut self, block: u32) -> Result<(), Error> {
        let zeros = vec![0u8; self.block_size as usize];
        self.write_block(block, &zeros)
    }

    /// Writes the superblock and group descriptors back.
    fn write_metadata(&mut self) -> Result<(), Error> {
        let superblock = self.superblock.clone();
        self.device.write(1024, &superblock)?;
        let mut table = vec![0u8; self.groups.len() * 32];
        self.device.read(self.descriptors_at, &mut table)?;
        for (descriptor, group) in table.as_chunks_mut::<32>().0.iter_mut().zip(&self.groups) {
            put16(descriptor, 12, group.free_blocks);
            put16(descriptor, 14, group.free_inodes);
            put16(descriptor, 16, group.directories);
        }
        self.device.write(self.descriptors_at, &table)
    }

    /// Marks a free bit in a bitmap block used and returns its index, or
    /// `None` if the first `limit` bits are all used.
    fn take_bit(&mut self, bitmap: u32, limit: u32) -> Result<Option<u32>, Error> {
        let mut bits = vec![0u8; self.block_size as usize];
        self.read_block(bitmap, &mut bits)?;
        for index in 0..limit {
            let (byte, bit) = ((index / 8) as usize, index % 8);
            if bits[byte] & (1 << bit) == 0 {
                bits[byte] |= 1 << bit;
                self.write_block(bitmap, &bits)?;
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    fn clear_bit(&mut self, bitmap: u32, index: u32) -> Result<(), Error> {
        let mut bits = vec![0u8; self.block_size as usize];
        self.read_block(bitmap, &mut bits)?;
        let (byte, bit) = ((index / 8) as usize, index % 8);
        if bits[byte] & (1 << bit) == 0 {
            return Err(Error::Corrupt);
        }
        bits[byte] &= !(1 << bit);
        self.write_block(bitmap, &bits)
    }

    /// Takes a free block, preferring `near`'s group, and zeroes it.
    fn alloc_block(&mut self, near: u32) -> Result<u32, Error> {
        let count = self.groups.len();
        let start = (near.saturating_sub(self.first_data_block) / self.blocks_per_group) as usize;
        let blocks_count = get32(&self.superblock, 4);
        for step in 0..count {
            let group = (start + step) % count;
            if self.groups[group].free_blocks == 0 {
                continue;
            }
            let first = self.first_data_block + group as u32 * self.blocks_per_group;
            let limit = self.blocks_per_group.min(blocks_count - first);
            if let Some(index) = self.take_bit(self.groups[group].block_bitmap, limit)? {
                self.groups[group].free_blocks -= 1;
                let free = get32(&self.superblock, 12) - 1;
                put32(&mut self.superblock, 12, free);
                self.write_metadata()?;
                let block = first + index;
                self.zero_block(block)?;
                return Ok(block);
            }
        }
        Err(Error::NoSpace)
    }

    fn free_block(&mut self, block: u32) -> Result<(), Error> {
        let relative = block
            .checked_sub(self.first_data_block)
            .ok_or(Error::Corrupt)?;
        let group = (relative / self.blocks_per_group) as usize;
        let bitmap = self.groups.get(group).ok_or(Error::Corrupt)?.block_bitmap;
        self.clear_bit(bitmap, relative % self.blocks_per_group)?;
        self.groups[group].free_blocks += 1;
        let free = get32(&self.superblock, 12) + 1;
        put32(&mut self.superblock, 12, free);
        self.write_metadata()
    }

    // ---- inodes ----

    fn inode_location(&self, inode: Inode) -> Result<u64, Error> {
        let count = get32(&self.superblock, 0);
        if inode == 0 || inode > count {
            return Err(Error::Corrupt);
        }
        let index = inode - 1;
        let group = &self.groups[(index / self.inodes_per_group) as usize];
        let offset = (index % self.inodes_per_group) as u64 * self.inode_size;
        Ok(group.inode_table as u64 * self.block_size + offset)
    }

    fn read_inode(&mut self, inode: Inode) -> Result<RawInode, Error> {
        let at = self.inode_location(inode)?;
        let mut raw = vec![0u8; self.inode_size as usize];
        self.device.read(at, &mut raw)?;
        Ok(RawInode(raw))
    }

    fn write_inode(&mut self, inode: Inode, raw: &RawInode) -> Result<(), Error> {
        let at = self.inode_location(inode)?;
        self.device.write(at, &raw.0)
    }

    fn alloc_inode(&mut self, directory: bool) -> Result<Inode, Error> {
        let first_usable = if get32(&self.superblock, 76) >= 1 {
            get32(&self.superblock, 84)
        } else {
            11
        };
        for group in 0..self.groups.len() {
            if self.groups[group].free_inodes == 0 {
                continue;
            }
            let bitmap = self.groups[group].inode_bitmap;
            let mut bits = vec![0u8; self.block_size as usize];
            self.read_block(bitmap, &mut bits)?;
            for index in 0..self.inodes_per_group {
                let inode = group as u32 * self.inodes_per_group + index + 1;
                let (byte, bit) = ((index / 8) as usize, index % 8);
                if inode < first_usable || bits[byte] & (1 << bit) != 0 {
                    continue;
                }
                bits[byte] |= 1 << bit;
                self.write_block(bitmap, &bits)?;
                let group = &mut self.groups[group];
                group.free_inodes -= 1;
                if directory {
                    group.directories += 1;
                }
                let free = get32(&self.superblock, 16) - 1;
                put32(&mut self.superblock, 16, free);
                self.write_metadata()?;
                return Ok(inode);
            }
        }
        Err(Error::NoSpace)
    }

    fn free_inode(&mut self, inode: Inode, directory: bool) -> Result<(), Error> {
        let index = inode - 1;
        let group = (index / self.inodes_per_group) as usize;
        let bitmap = self.groups[group].inode_bitmap;
        self.clear_bit(bitmap, index % self.inodes_per_group)?;
        let group = &mut self.groups[group];
        group.free_inodes += 1;
        if directory {
            group.directories = group.directories.saturating_sub(1);
        }
        let free = get32(&self.superblock, 16) + 1;
        put32(&mut self.superblock, 16, free);
        self.write_metadata()
    }

    // ---- file contents ----

    fn pointers_per_block(&self) -> u64 {
        self.block_size / 4
    }

    fn path_of(&self, logical: u64) -> Result<Path, Error> {
        let per = self.pointers_per_block();
        if logical < 12 {
            return Ok(Path::Direct(logical as usize));
        }
        let mut rest = logical - 12;
        if rest < per {
            return Ok(Path::Indirect(12, [rest as u32, 0, 0], 1));
        }
        rest -= per;
        if rest < per * per {
            return Ok(Path::Indirect(
                13,
                [(rest / per) as u32, (rest % per) as u32, 0],
                2,
            ));
        }
        rest -= per * per;
        if rest < per * per * per {
            return Ok(Path::Indirect(
                14,
                [
                    (rest / (per * per)) as u32,
                    (rest / per % per) as u32,
                    (rest % per) as u32,
                ],
                3,
            ));
        }
        Err(Error::TooLarge)
    }

    fn read_pointer(&mut self, block: u32, index: u32) -> Result<u32, Error> {
        let mut bytes = [0u8; 4];
        self.device.read(
            block as u64 * self.block_size + index as u64 * 4,
            &mut bytes,
        )?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn write_pointer(&mut self, block: u32, index: u32, value: u32) -> Result<(), Error> {
        self.device.write(
            block as u64 * self.block_size + index as u64 * 4,
            &value.to_le_bytes(),
        )
    }

    /// The disk block holding logical block `logical` of a file, if any.
    /// With `allocate`, missing blocks (and indirect blocks) are added.
    fn map_block(
        &mut self,
        raw: &mut RawInode,
        logical: u64,
        allocate: bool,
    ) -> Result<Option<u32>, Error> {
        let sectors_per_block = (self.block_size / 512) as u32;
        let near = raw.block(0);
        let grow = |this: &mut Self, raw: &mut RawInode| -> Result<u32, Error> {
            let block = this.alloc_block(near)?;
            raw.set_sectors(raw.sectors() + sectors_per_block);
            Ok(block)
        };
        match self.path_of(logical)? {
            Path::Direct(index) => {
                let block = raw.block(index);
                if block != 0 || !allocate {
                    return Ok((block != 0).then_some(block));
                }
                let block = grow(self, raw)?;
                raw.set_block(index, block);
                Ok(Some(block))
            }
            Path::Indirect(slot, indexes, depth) => {
                let mut current = raw.block(slot);
                if current == 0 {
                    if !allocate {
                        return Ok(None);
                    }
                    current = grow(self, raw)?;
                    raw.set_block(slot, current);
                }
                for &index in &indexes[..depth] {
                    let next = self.read_pointer(current, index)?;
                    if next != 0 {
                        current = next;
                        continue;
                    }
                    if !allocate {
                        return Ok(None);
                    }
                    let block = grow(self, raw)?;
                    self.write_pointer(current, index, block)?;
                    current = block;
                }
                Ok(Some(current))
            }
        }
    }

    fn read_raw(
        &mut self,
        raw: &mut RawInode,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, Error> {
        let size = raw.size();
        if offset >= size {
            return Ok(0);
        }
        let len = (buffer.len() as u64).min(size - offset) as usize;
        let mut done = 0;
        while done < len {
            let position = offset + done as u64;
            let logical = position / self.block_size;
            let within = (position % self.block_size) as usize;
            let chunk = (self.block_size as usize - within).min(len - done);
            match self.map_block(raw, logical, false)? {
                Some(block) => self.device.read(
                    block as u64 * self.block_size + within as u64,
                    &mut buffer[done..done + chunk],
                )?,
                // A hole reads as zeros.
                None => buffer[done..done + chunk].fill(0),
            }
            done += chunk;
        }
        Ok(len)
    }

    fn write_raw(&mut self, raw: &mut RawInode, offset: u64, data: &[u8]) -> Result<usize, Error> {
        let mut done = 0;
        while done < data.len() {
            let position = offset + done as u64;
            let logical = position / self.block_size;
            let within = (position % self.block_size) as usize;
            let chunk = (self.block_size as usize - within).min(data.len() - done);
            let block = self.map_block(raw, logical, true)?.ok_or(Error::Corrupt)?;
            self.device.write(
                block as u64 * self.block_size + within as u64,
                &data[done..done + chunk],
            )?;
            done += chunk;
        }
        let end = offset + data.len() as u64;
        if end > raw.size() {
            raw.set_size(end);
        }
        Ok(data.len())
    }

    /// Frees the blocks of a file from logical block `keep` on.
    fn free_from(&mut self, raw: &mut RawInode, keep: u64) -> Result<(), Error> {
        let sectors_per_block = (self.block_size / 512) as u32;
        let per = self.pointers_per_block();
        // Direct blocks.
        for index in (keep.min(12) as usize)..12 {
            let block = raw.block(index);
            if block != 0 {
                self.free_block(block)?;
                raw.set_block(index, 0);
                raw.set_sectors(raw.sectors().saturating_sub(sectors_per_block));
            }
        }
        // Indirect trees: (slot, first logical block, blocks covered).
        let trees = [
            (12usize, 12u64, per, 1u32),
            (13, 12 + per, per * per, 2),
            (14, 12 + per + per * per, per * per * per, 3),
        ];
        for (slot, first, covered, depth) in trees {
            let root = raw.block(slot);
            if root == 0 || keep >= first + covered {
                continue;
            }
            let keep_within = keep.saturating_sub(first);
            let emptied = self.free_tree(root, depth, keep_within, covered / per, raw)?;
            if emptied {
                self.free_block(root)?;
                raw.set_block(slot, 0);
                raw.set_sectors(raw.sectors().saturating_sub(sectors_per_block));
            }
        }
        Ok(())
    }

    /// Frees what an indirect block points to from logical block `keep`
    /// (relative to the block) on. Returns whether nothing is left in it.
    fn free_tree(
        &mut self,
        block: u32,
        depth: u32,
        keep: u64,
        per_entry: u64,
        raw: &mut RawInode,
    ) -> Result<bool, Error> {
        let sectors_per_block = (self.block_size / 512) as u32;
        let per = self.pointers_per_block();
        let mut pointers = vec![0u8; self.block_size as usize];
        self.read_block(block, &mut pointers)?;
        let mut empty = true;
        for index in 0..per {
            let child = get32(&pointers, index as usize * 4);
            if child == 0 {
                continue;
            }
            let start = index * per_entry;
            if keep >= start + per_entry {
                empty = false;
                continue;
            }
            let child_empty = if depth == 1 {
                true
            } else {
                self.free_tree(
                    child,
                    depth - 1,
                    keep.saturating_sub(start),
                    per_entry / per,
                    raw,
                )?
            };
            if child_empty {
                self.free_block(child)?;
                raw.set_sectors(raw.sectors().saturating_sub(sectors_per_block));
                put32(&mut pointers, index as usize * 4, 0);
            } else {
                empty = false;
            }
        }
        self.write_block(block, &pointers)?;
        Ok(empty)
    }

    // ---- public file operations ----

    pub fn stat(&mut self, inode: Inode) -> Result<Stat, Error> {
        let raw = self.read_inode(inode)?;
        Ok(Stat {
            kind: raw.kind(),
            mode: (raw.mode() & 0o7777) as u32,
            size: raw.size(),
            links: raw.links() as u32,
            modified: raw.modified() as u64,
            uid: raw.owner().0,
            gid: raw.owner().1,
        })
    }

    /// Gives `inode` to user `uid` and group `gid`; `None` keeps one.
    pub fn set_owner(
        &mut self,
        inode: Inode,
        uid: Option<u32>,
        gid: Option<u32>,
    ) -> Result<(), Error> {
        let mut raw = self.read_inode(inode)?;
        let (old_uid, old_gid) = raw.owner();
        raw.set_owner(uid.unwrap_or(old_uid), gid.unwrap_or(old_gid));
        self.write_inode(inode, &raw)
    }

    /// Copies from `offset` into `buffer`. Returns how much; 0 at the end.
    pub fn read(&mut self, inode: Inode, offset: u64, buffer: &mut [u8]) -> Result<usize, Error> {
        let mut raw = self.read_inode(inode)?;
        if raw.kind() == Kind::Directory {
            return Err(Error::IsDirectory);
        }
        self.read_raw(&mut raw, offset, buffer)
    }

    /// Writes `data` at `offset`; gaps read as zeros.
    pub fn write(&mut self, inode: Inode, offset: u64, data: &[u8]) -> Result<usize, Error> {
        let mut raw = self.read_inode(inode)?;
        if raw.kind() == Kind::Directory {
            return Err(Error::IsDirectory);
        }
        let result = self.write_raw(&mut raw, offset, data);
        raw.set_times(self.now);
        self.write_inode(inode, &raw)?;
        result
    }

    pub fn truncate(&mut self, inode: Inode, size: u64) -> Result<(), Error> {
        let mut raw = self.read_inode(inode)?;
        if raw.kind() == Kind::Directory {
            return Err(Error::IsDirectory);
        }
        if size < raw.size() {
            let keep = size.div_ceil(self.block_size);
            self.free_from(&mut raw, keep)?;
            // The rest of the last kept block must read as zeros if the
            // file grows again.
            let within = size % self.block_size;
            if within != 0
                && let Some(block) = self.map_block(&mut raw, size / self.block_size, false)?
            {
                let zeros = vec![0u8; (self.block_size - within) as usize];
                self.device
                    .write(block as u64 * self.block_size + within, &zeros)?;
            }
        }
        raw.set_size(size);
        raw.set_times(self.now);
        self.write_inode(inode, &raw)
    }

    pub fn set_mode(&mut self, inode: Inode, mode: u32) -> Result<(), Error> {
        let mut raw = self.read_inode(inode)?;
        raw.set_mode((raw.mode() & S_IFMT) | (mode as u16 & 0o7777));
        self.write_inode(inode, &raw)
    }

    pub fn set_modified(&mut self, inode: Inode, seconds: u32) -> Result<(), Error> {
        let mut raw = self.read_inode(inode)?;
        put32(&mut raw.0, 16, seconds);
        self.write_inode(inode, &raw)
    }

    // ---- directories ----

    /// Calls `each` with every entry of a directory (name, inode, file
    /// type) until it returns `false`.
    fn scan(
        &mut self,
        directory: Inode,
        mut each: impl FnMut(&[u8], Inode, u8) -> bool,
    ) -> Result<(), Error> {
        let mut raw = self.read_inode(directory)?;
        if raw.kind() != Kind::Directory {
            return Err(Error::NotDirectory);
        }
        let size = raw.size();
        let mut block = vec![0u8; self.block_size as usize];
        let mut offset = 0;
        while offset < size {
            self.read_raw(&mut raw, offset, &mut block)?;
            let mut at = 0;
            while at + 8 <= block.len() {
                let inode = get32(&block, at);
                let length = get16(&block, at + 4) as usize;
                let name_len = block[at + 6] as usize;
                if length < 8 || at + length > block.len() || name_len + 8 > length {
                    return Err(Error::Corrupt);
                }
                if inode != 0 && !each(&block[at + 8..at + 8 + name_len], inode, block[at + 7]) {
                    return Ok(());
                }
                at += length;
            }
            offset += self.block_size;
        }
        Ok(())
    }

    pub fn lookup(&mut self, directory: Inode, name: &[u8]) -> Result<Inode, Error> {
        let mut found = None;
        self.scan(directory, |entry, inode, _| {
            if entry == name {
                found = Some(inode);
                false
            } else {
                true
            }
        })?;
        found.ok_or(Error::NotFound)
    }

    /// The `index`-th entry of a directory, `.` and `..` left out: name,
    /// inode and kind; `None` past the last.
    pub fn read_dir(
        &mut self,
        directory: Inode,
        index: usize,
    ) -> Result<Option<(Vec<u8>, Inode, Kind)>, Error> {
        let mut seen = 0;
        let mut found = None;
        self.scan(directory, |name, inode, kind| {
            if name == b"." || name == b".." {
                return true;
            }
            if seen == index {
                let kind = match kind {
                    FT_REG => Kind::File,
                    FT_DIR => Kind::Directory,
                    FT_SYMLINK => Kind::Symlink,
                    _ => Kind::Other,
                };
                found = Some((name.to_vec(), inode, kind));
                return false;
            }
            seen += 1;
            true
        })?;
        Ok(found)
    }

    /// Adds an entry for `inode` to `directory`.
    fn add_entry(
        &mut self,
        directory: Inode,
        name: &[u8],
        inode: Inode,
        kind: u8,
    ) -> Result<(), Error> {
        let needed = (8 + name.len()).next_multiple_of(4);
        let mut raw = self.read_inode(directory)?;
        let size = raw.size();
        let mut block = vec![0u8; self.block_size as usize];
        let mut offset = 0;
        while offset < size {
            self.read_raw(&mut raw, offset, &mut block)?;
            let mut at = 0;
            while at + 8 <= block.len() {
                let used_inode = get32(&block, at);
                let length = get16(&block, at + 4) as usize;
                if length < 8 || at + length > block.len() {
                    return Err(Error::Corrupt);
                }
                let used = if used_inode == 0 {
                    0
                } else {
                    (8 + block[at + 6] as usize).next_multiple_of(4)
                };
                if length - used >= needed {
                    // Split the entry: the new one takes the room after it.
                    let new_at = if used == 0 {
                        at
                    } else {
                        put16(&mut block, at + 4, used as u16);
                        at + used
                    };
                    let new_length = if used == 0 { length } else { length - used };
                    write_entry(&mut block[new_at..], inode, new_length, name, kind);
                    self.write_raw(&mut raw, offset, &block)?;
                    raw.set_times(self.now);
                    return self.write_inode(directory, &raw);
                }
                at += length;
            }
            offset += self.block_size;
        }
        // No room: a new block with one entry spanning it.
        block.fill(0);
        let block_len = block.len();
        write_entry(&mut block, inode, block_len, name, kind);
        self.write_raw(&mut raw, size, &block)?;
        raw.set_times(self.now);
        self.write_inode(directory, &raw)
    }

    /// Removes the entry named `name`. Returns its inode.
    fn remove_entry(&mut self, directory: Inode, name: &[u8]) -> Result<Inode, Error> {
        let mut raw = self.read_inode(directory)?;
        let size = raw.size();
        let mut block = vec![0u8; self.block_size as usize];
        let mut offset = 0;
        while offset < size {
            self.read_raw(&mut raw, offset, &mut block)?;
            let mut at = 0;
            let mut previous: Option<usize> = None;
            while at + 8 <= block.len() {
                let inode = get32(&block, at);
                let length = get16(&block, at + 4) as usize;
                let name_len = block[at + 6] as usize;
                if length < 8 || at + length > block.len() {
                    return Err(Error::Corrupt);
                }
                if inode != 0 && &block[at + 8..at + 8 + name_len] == name {
                    match previous {
                        // Merge into the entry before.
                        Some(before) => {
                            let merged = get16(&block, before + 4) as usize + length;
                            put16(&mut block, before + 4, merged as u16);
                        }
                        // The first entry of a block is only emptied.
                        None => put32(&mut block, at, 0),
                    }
                    self.write_raw(&mut raw, offset, &block)?;
                    raw.set_times(self.now);
                    self.write_inode(directory, &raw)?;
                    return Ok(inode);
                }
                previous = Some(at);
                at += length;
            }
            offset += self.block_size;
        }
        Err(Error::NotFound)
    }

    fn check_name(name: &[u8]) -> Result<(), Error> {
        if name.is_empty()
            || name.len() > MAX_NAME
            || name == b"."
            || name == b".."
            || name.iter().any(|&b| b == b'/' || b == 0)
        {
            return Err(Error::InvalidName);
        }
        Ok(())
    }

    fn new_inode(
        &mut self,
        mode: u16,
        links: u16,
        directory: bool,
    ) -> Result<(Inode, RawInode), Error> {
        let inode = self.alloc_inode(directory)?;
        let mut raw = RawInode(vec![0u8; self.inode_size as usize]);
        raw.set_mode(mode);
        raw.set_links(links);
        raw.set_times(self.now);
        if self.inode_size > 128 {
            // Extra inode fields in use: none beyond the standard ones.
            put16(&mut raw.0, 128, 32);
        }
        Ok((inode, raw))
    }

    /// Creates an empty file in `directory`.
    pub fn create(&mut self, directory: Inode, name: &[u8], mode: u32) -> Result<Inode, Error> {
        Self::check_name(name)?;
        if self.lookup(directory, name).is_ok() {
            return Err(Error::Exists);
        }
        let (inode, raw) = self.new_inode(S_IFREG | (mode as u16 & 0o7777), 1, false)?;
        self.write_inode(inode, &raw)?;
        if let Err(error) = self.add_entry(directory, name, inode, FT_REG) {
            self.free_inode(inode, false)?;
            return Err(error);
        }
        Ok(inode)
    }

    pub fn mkdir(&mut self, directory: Inode, name: &[u8], mode: u32) -> Result<Inode, Error> {
        Self::check_name(name)?;
        if self.lookup(directory, name).is_ok() {
            return Err(Error::Exists);
        }
        let (inode, mut raw) = self.new_inode(S_IFDIR | (mode as u16 & 0o7777), 2, true)?;
        // `.` and `..` in a block of their own.
        let mut block = vec![0u8; self.block_size as usize];
        write_entry(&mut block, inode, 12, b".", FT_DIR);
        let rest = block.len() - 12;
        write_entry(&mut block[12..], directory, rest, b"..", FT_DIR);
        self.write_raw(&mut raw, 0, &block)?;
        self.write_inode(inode, &raw)?;
        if let Err(error) = self.add_entry(directory, name, inode, FT_DIR) {
            self.free_from(&mut raw, 0)?;
            self.free_inode(inode, true)?;
            return Err(error);
        }
        let mut parent = self.read_inode(directory)?;
        parent.set_links(parent.links() + 1);
        self.write_inode(directory, &parent)?;
        Ok(inode)
    }

    /// Gives `inode` another name in `directory`.
    pub fn link(&mut self, directory: Inode, name: &[u8], inode: Inode) -> Result<(), Error> {
        Self::check_name(name)?;
        let mut raw = self.read_inode(inode)?;
        if raw.kind() == Kind::Directory {
            return Err(Error::IsDirectory);
        }
        if self.lookup(directory, name).is_ok() {
            return Err(Error::Exists);
        }
        self.add_entry(directory, name, inode, file_type(raw.kind()))?;
        raw.set_links(raw.links() + 1);
        self.write_inode(inode, &raw)
    }

    /// Removes a name: a file, or (with `directory`) an empty directory.
    /// Returns the inode and whether it has no names left; the caller
    /// frees it with [`release`](Self::release) once nothing has it open.
    pub fn unlink(
        &mut self,
        parent: Inode,
        name: &[u8],
        directory: bool,
    ) -> Result<(Inode, bool), Error> {
        Self::check_name(name)?;
        let inode = self.lookup(parent, name)?;
        let mut raw = self.read_inode(inode)?;
        match (raw.kind() == Kind::Directory, directory) {
            (true, false) => return Err(Error::IsDirectory),
            (false, true) => return Err(Error::NotDirectory),
            (true, true) => {
                let mut empty = true;
                self.scan(inode, |name, _, _| {
                    empty = name == b"." || name == b"..";
                    empty
                })?;
                if !empty {
                    return Err(Error::NotEmpty);
                }
            }
            (false, false) => {}
        }
        self.remove_entry(parent, name)?;
        if directory {
            raw.set_links(0);
            let mut up = self.read_inode(parent)?;
            up.set_links(up.links().saturating_sub(1));
            self.write_inode(parent, &up)?;
        } else {
            raw.set_links(raw.links().saturating_sub(1));
        }
        self.write_inode(inode, &raw)?;
        Ok((inode, raw.links() == 0))
    }

    /// Frees an inode with no names, and its blocks.
    pub fn release(&mut self, inode: Inode) -> Result<(), Error> {
        let mut raw = self.read_inode(inode)?;
        if raw.links() != 0 {
            return Ok(());
        }
        let directory = raw.kind() == Kind::Directory;
        self.free_from(&mut raw, 0)?;
        raw.set_size(0);
        // The deletion time marks the inode free for checkers.
        put32(&mut raw.0, 20, self.now.max(1));
        raw.set_mode(0);
        self.write_inode(inode, &raw)?;
        self.free_inode(inode, directory)
    }

    /// Moves `name` in `from` to `to_name` in `to`, replacing a file there.
    /// Returns an inode that lost its last name, for [`release`](Self::release).
    pub fn rename(
        &mut self,
        from: Inode,
        name: &[u8],
        to: Inode,
        to_name: &[u8],
    ) -> Result<Option<Inode>, Error> {
        Self::check_name(name)?;
        Self::check_name(to_name)?;
        let inode = self.lookup(from, name)?;
        if from == to && name == to_name {
            return Ok(None);
        }
        let raw = self.read_inode(inode)?;
        let is_directory = raw.kind() == Kind::Directory;
        if is_directory {
            // Not into itself or below.
            let mut ancestor = to;
            loop {
                if ancestor == inode {
                    return Err(Error::InvalidName);
                }
                if ancestor == ROOT {
                    break;
                }
                ancestor = self.lookup(ancestor, b"..")?;
            }
        }
        let mut orphan = None;
        if let Ok(existing) = self.lookup(to, to_name) {
            let (old, unused) = self.unlink(to, to_name, false)?;
            if unused {
                orphan = Some(old);
            }
            let _ = existing;
        }
        self.remove_entry(from, name)?;
        self.add_entry(to, to_name, inode, file_type(raw.kind()))?;
        if is_directory && from != to {
            // `..` now names the new parent.
            self.remove_entry(inode, b"..")?;
            self.add_entry(inode, b"..", to, FT_DIR)?;
            let mut old_parent = self.read_inode(from)?;
            old_parent.set_links(old_parent.links().saturating_sub(1));
            self.write_inode(from, &old_parent)?;
            let mut new_parent = self.read_inode(to)?;
            new_parent.set_links(new_parent.links() + 1);
            self.write_inode(to, &new_parent)?;
        }
        Ok(orphan)
    }

    /// Clears the directory index flag on a directory, as old drivers do
    /// when they change one; kept for images made with indexing.
    pub fn clear_index(&mut self, directory: Inode) -> Result<(), Error> {
        let mut raw = self.read_inode(directory)?;
        raw.set_flags(raw.flags() & !INODE_INDEX_FLAG);
        self.write_inode(directory, &raw)
    }
}

fn file_type(kind: Kind) -> u8 {
    match kind {
        Kind::File => FT_REG,
        Kind::Directory => FT_DIR,
        Kind::Symlink => FT_SYMLINK,
        Kind::Other => 0,
    }
}

fn write_entry(at: &mut [u8], inode: Inode, length: usize, name: &[u8], kind: u8) {
    put32(at, 0, inode);
    put16(at, 4, length as u16);
    at[6] = name.len() as u8;
    at[7] = kind;
    at[8..8 + name.len()].copy_from_slice(name);
}

#[cfg(test)]
mod tests;
