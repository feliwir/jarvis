//! ELF64 executable parsing: the format of a program, statically linked or
//! position-independent with an interpreter (the dynamic linker).
//!
//! Shared by the two loaders: the kernel's, which only loads init, and
//! the one in the runtime library, which loads everything else.
//!
//! The image is untrusted input: every offset and size is checked, and
//! nothing here panics on malformed data.

const HEADER_SIZE: usize = 64;
/// Size of a program header (`AT_PHENT`).
pub const PROGRAM_HEADER_SIZE: usize = 56;
const TYPE_EXECUTABLE: u16 = 2;
/// Position-independent: a library, the dynamic linker, or an executable
/// built as one (PIE).
const TYPE_SHARED: u16 = 3;
const SEGMENT_LOAD: u32 = 1;
const SEGMENT_INTERPRETER: u32 = 3;
const SEGMENT_PROGRAM_HEADERS: u32 = 6;
/// Longest interpreter path accepted.
const INTERPRETER_MAX: usize = 255;
const FLAG_EXECUTE: u32 = 1;
const FLAG_WRITE: u32 = 2;

/// `e_machine` value for x86_64.
pub const MACHINE_X86_64: u16 = 62;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    /// Not a little-endian ELF64 file.
    NotElf,
    /// Neither an executable nor position-independent.
    NotExecutable,
    /// Built for a different CPU architecture.
    WrongMachine,
    /// A header points outside the file or describes an impossible layout.
    Malformed,
}

/// A validated view of an executable image.
#[derive(Debug)]
pub struct Elf<'a> {
    data: &'a [u8],
    entry: u64,
    program_headers: usize,
    program_header_count: usize,
    shared: bool,
}

/// A part of the image to map into memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    pub address: u64,
    /// Size in memory. Bytes beyond `data` are zero.
    pub size: u64,
    /// Contents from the file; never longer than `size`.
    pub data: &'a [u8],
    pub writable: bool,
    pub executable: bool,
}

fn bytes<const N: usize>(data: &[u8], offset: usize) -> Option<[u8; N]> {
    data.get(offset..offset.checked_add(N)?)?.try_into().ok()
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    bytes(data, offset).map(u16::from_le_bytes)
}

fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    bytes(data, offset).map(u32::from_le_bytes)
}

fn u64_at(data: &[u8], offset: usize) -> Option<u64> {
    bytes(data, offset).map(u64::from_le_bytes)
}

impl<'a> Elf<'a> {
    /// Checks the file header. `machine` is the `e_machine` the caller can run.
    pub fn parse(data: &'a [u8], machine: u16) -> Result<Self, ElfError> {
        // Magic, 64-bit class, little-endian.
        if data.len() < HEADER_SIZE || data[..6] != [0x7f, b'E', b'L', b'F', 2, 1] {
            return Err(ElfError::NotElf);
        }
        let field16 = |offset| u16_at(data, offset).ok_or(ElfError::Malformed);
        let shared = match field16(16)? {
            TYPE_EXECUTABLE => false,
            TYPE_SHARED => true,
            _ => return Err(ElfError::NotExecutable),
        };
        if field16(18)? != machine {
            return Err(ElfError::WrongMachine);
        }
        let entry = u64_at(data, 24).ok_or(ElfError::Malformed)?;
        let program_headers = u64_at(data, 32).ok_or(ElfError::Malformed)?;
        let program_header_count = field16(56)? as usize;
        if program_header_count > 0 && field16(54)? as usize != PROGRAM_HEADER_SIZE {
            return Err(ElfError::Malformed);
        }
        let program_headers = usize::try_from(program_headers).map_err(|_| ElfError::Malformed)?;
        let table_end = program_header_count
            .checked_mul(PROGRAM_HEADER_SIZE)
            .and_then(|size| size.checked_add(program_headers))
            .ok_or(ElfError::Malformed)?;
        if table_end > data.len() {
            return Err(ElfError::Malformed);
        }
        Ok(Self {
            data,
            entry,
            program_headers,
            program_header_count,
            shared,
        })
    }

    /// The entry point; for a position-independent image, relative to
    /// where it is loaded.
    pub fn entry(&self) -> u64 {
        self.entry
    }

    /// Whether the image is position-independent: its addresses are
    /// relative to wherever it is loaded.
    pub fn position_independent(&self) -> bool {
        self.shared
    }

    /// How many program headers there are (`AT_PHNUM`).
    pub fn program_header_count(&self) -> usize {
        self.program_header_count
    }

    /// The address the program headers have in memory once the image is
    /// loaded (`AT_PHDR`, before adding the load address): the
    /// `PT_PHDR` entry's, or else where a loaded segment holds them.
    pub fn program_headers_address(&self) -> Option<u64> {
        let offset = self.program_headers as u64;
        let mut in_segment = None;
        for index in 0..self.program_header_count {
            let (kind, file_offset, address, file_size) = self.header(index).ok()?;
            if kind == SEGMENT_PROGRAM_HEADERS {
                return Some(address);
            }
            if kind == SEGMENT_LOAD
                && in_segment.is_none()
                && file_offset <= offset
                && offset - file_offset < file_size
            {
                in_segment = Some(address + (offset - file_offset));
            }
        }
        in_segment
    }

    /// The path of the program's interpreter (`PT_INTERP`, without its
    /// terminating zero), if it has one: a dynamically linked program is
    /// started there.
    pub fn interpreter(&self) -> Result<Option<&'a [u8]>, ElfError> {
        for index in 0..self.program_header_count {
            let (kind, offset, _, size) = self.header(index)?;
            if kind != SEGMENT_INTERPRETER {
                continue;
            }
            let start = usize::try_from(offset).map_err(|_| ElfError::Malformed)?;
            let length = usize::try_from(size).map_err(|_| ElfError::Malformed)?;
            let end = start.checked_add(length).ok_or(ElfError::Malformed)?;
            let path = self.data.get(start..end).ok_or(ElfError::Malformed)?;
            let path = path.strip_suffix(&[0]).unwrap_or(path);
            if path.is_empty() || path.len() > INTERPRETER_MAX || path.contains(&0) {
                return Err(ElfError::Malformed);
            }
            return Ok(Some(path));
        }
        Ok(None)
    }

    /// Kind, file offset, address and file size of program header `index`.
    fn header(&self, index: usize) -> Result<(u32, u64, u64, u64), ElfError> {
        // In bounds: `parse` checked the whole table.
        let header = self.program_headers + index * PROGRAM_HEADER_SIZE;
        let field64 = |offset| u64_at(self.data, header + offset).ok_or(ElfError::Malformed);
        let kind = u32_at(self.data, header).ok_or(ElfError::Malformed)?;
        Ok((kind, field64(8)?, field64(16)?, field64(32)?))
    }

    /// The loadable segments, in file order.
    pub fn segments(&self) -> impl Iterator<Item = Result<Segment<'a>, ElfError>> + '_ {
        (0..self.program_header_count).filter_map(|index| self.segment(index).transpose())
    }

    /// `Ok(None)` for program headers that are not loadable segments.
    fn segment(&self, index: usize) -> Result<Option<Segment<'a>>, ElfError> {
        // In bounds: `parse` checked the whole table.
        let header = self.program_headers + index * PROGRAM_HEADER_SIZE;
        let field64 = |offset| u64_at(self.data, header + offset).ok_or(ElfError::Malformed);
        if u32_at(self.data, header).ok_or(ElfError::Malformed)? != SEGMENT_LOAD {
            return Ok(None);
        }
        let flags = u32_at(self.data, header + 4).ok_or(ElfError::Malformed)?;
        let (offset, address, file_size, size) =
            (field64(8)?, field64(16)?, field64(32)?, field64(40)?);

        if file_size > size || address.checked_add(size).is_none() {
            return Err(ElfError::Malformed);
        }
        let start = usize::try_from(offset).map_err(|_| ElfError::Malformed)?;
        let end = usize::try_from(file_size)
            .ok()
            .and_then(|len| start.checked_add(len))
            .ok_or(ElfError::Malformed)?;
        let data = self.data.get(start..end).ok_or(ElfError::Malformed)?;
        Ok(Some(Segment {
            address,
            size,
            data,
            writable: flags & FLAG_WRITE != 0,
            executable: flags & FLAG_EXECUTE != 0,
        }))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    struct Header {
        kind: u32,
        flags: u32,
        offset: u64,
        address: u64,
        file_size: u64,
        size: u64,
    }

    const LOAD: u32 = 1;
    const NOTE: u32 = 4;

    /// Builds an image with the given program headers followed by `payload`,
    /// which starts at file offset `payload_offset(headers.len())`.
    fn image(headers: &[Header], payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_SIZE];
        out[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
        out[16..18].copy_from_slice(&TYPE_EXECUTABLE.to_le_bytes());
        out[18..20].copy_from_slice(&MACHINE_X86_64.to_le_bytes());
        out[24..32].copy_from_slice(&0x40_1000u64.to_le_bytes());
        out[32..40].copy_from_slice(&(HEADER_SIZE as u64).to_le_bytes());
        out[54..56].copy_from_slice(&(PROGRAM_HEADER_SIZE as u16).to_le_bytes());
        out[56..58].copy_from_slice(&(headers.len() as u16).to_le_bytes());
        for h in headers {
            out.extend(h.kind.to_le_bytes());
            out.extend(h.flags.to_le_bytes());
            out.extend(h.offset.to_le_bytes());
            out.extend(h.address.to_le_bytes());
            out.extend(0u64.to_le_bytes()); // physical address, unused
            out.extend(h.file_size.to_le_bytes());
            out.extend(h.size.to_le_bytes());
            out.extend(0x1000u64.to_le_bytes()); // alignment, unused
        }
        out.extend(payload);
        out
    }

    fn payload_offset(headers: usize) -> u64 {
        (HEADER_SIZE + headers * PROGRAM_HEADER_SIZE) as u64
    }

    fn load(flags: u32, offset: u64, address: u64, file_size: u64, size: u64) -> Header {
        Header {
            kind: LOAD,
            flags,
            offset,
            address,
            file_size,
            size,
        }
    }

    fn segments(image: &[u8]) -> Vec<Result<Segment<'_>, ElfError>> {
        Elf::parse(image, MACHINE_X86_64)
            .unwrap()
            .segments()
            .collect()
    }

    #[test]
    fn parses_loadable_segments_and_skips_others() {
        let at = payload_offset(3);
        let image = image(
            &[
                load(FLAG_EXECUTE | 4, at, 0x40_0000, 4, 4),
                Header {
                    kind: NOTE,
                    flags: 4,
                    offset: at,
                    address: 0,
                    file_size: 4,
                    size: 4,
                },
                load(FLAG_WRITE | 4, at + 4, 0x40_1000, 2, 0x3000),
            ],
            b"codeda",
        );
        let elf = Elf::parse(&image, MACHINE_X86_64).unwrap();
        assert_eq!(elf.entry(), 0x40_1000);
        let found: Vec<_> = elf.segments().map(Result::unwrap).collect();
        assert_eq!(
            found,
            [
                Segment {
                    address: 0x40_0000,
                    size: 4,
                    data: b"code",
                    writable: false,
                    executable: true
                },
                Segment {
                    address: 0x40_1000,
                    size: 0x3000,
                    data: b"da",
                    writable: true,
                    executable: false
                },
            ]
        );
    }

    #[test]
    fn rejects_non_elf_input() {
        assert_eq!(
            Elf::parse(b"", MACHINE_X86_64).unwrap_err(),
            ElfError::NotElf
        );
        assert_eq!(
            Elf::parse(&[0; 200], MACHINE_X86_64).unwrap_err(),
            ElfError::NotElf
        );
        let mut big_endian = image(&[], b"");
        big_endian[5] = 2;
        assert_eq!(
            Elf::parse(&big_endian, MACHINE_X86_64).unwrap_err(),
            ElfError::NotElf
        );
    }

    #[test]
    fn rejects_wrong_type_and_machine() {
        let mut relocatable = image(&[], b"");
        relocatable[16] = 1;
        assert_eq!(
            Elf::parse(&relocatable, MACHINE_X86_64).unwrap_err(),
            ElfError::NotExecutable
        );
        assert_eq!(
            Elf::parse(&image(&[], b""), 183).unwrap_err(),
            ElfError::WrongMachine
        );
    }

    #[test]
    fn finds_the_interpreter_and_the_program_headers() {
        let at = payload_offset(3);
        let mut image = image(
            &[
                load(5, 0, 0, at + 11, at + 11),
                Header {
                    kind: SEGMENT_INTERPRETER,
                    flags: 4,
                    offset: at,
                    address: at,
                    file_size: 11,
                    size: 11,
                },
                load(6, at + 11, 0x2000, 4, 4),
            ],
            b"/lib/ld.so\0data",
        );
        image[16] = 3;
        let elf = Elf::parse(&image, MACHINE_X86_64).unwrap();
        assert!(elf.position_independent());
        assert_eq!(elf.interpreter(), Ok(Some(&b"/lib/ld.so\0"[..10])));
        assert_eq!(elf.program_header_count(), 3);
        // In the first segment, which starts at the file's start.
        assert_eq!(elf.program_headers_address(), Some(HEADER_SIZE as u64));

        // A path with a zero inside is no path.
        let at = payload_offset(1);
        let bad = image_with_interpreter(at, b"/lib\0x\0");
        assert_eq!(
            Elf::parse(&bad, MACHINE_X86_64).unwrap().interpreter(),
            Err(ElfError::Malformed)
        );
    }

    fn image_with_interpreter(at: u64, path: &[u8]) -> Vec<u8> {
        image(
            &[Header {
                kind: SEGMENT_INTERPRETER,
                flags: 4,
                offset: at,
                address: 0,
                file_size: path.len() as u64,
                size: path.len() as u64,
            }],
            path,
        )
    }

    #[test]
    fn rejects_program_headers_outside_the_file() {
        let mut truncated = image(&[load(4, 0, 0, 0, 0)], b"");
        truncated.truncate(HEADER_SIZE + 10);
        assert_eq!(
            Elf::parse(&truncated, MACHINE_X86_64).unwrap_err(),
            ElfError::Malformed
        );

        let mut far = image(&[], b"");
        far[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        far[56] = 1;
        far[54] = PROGRAM_HEADER_SIZE as u8;
        assert_eq!(
            Elf::parse(&far, MACHINE_X86_64).unwrap_err(),
            ElfError::Malformed
        );
    }

    #[test]
    fn rejects_bad_segments() {
        let at = payload_offset(1);
        let cases = [
            load(4, at, 0x1000, 8, 4),           // more file bytes than memory
            load(4, at, 0x1000, 100, 100),       // data past the end of the file
            load(4, u64::MAX - 1, 0x1000, 4, 4), // offset overflow
            load(4, at, u64::MAX - 2, 4, 4),     // address range overflow
        ];
        for header in cases {
            let image = image(&[header], b"data");
            assert_eq!(segments(&image), [Err(ElfError::Malformed)]);
        }
    }

    /// Every truncation and every single-byte corruption of a valid image
    /// must be handled without panicking.
    #[test]
    fn never_panics_on_damaged_input() {
        let at = payload_offset(2);
        let good = image(
            &[
                load(5, at, 0x40_0000, 4, 4),
                load(6, at + 4, 0x40_1000, 4, 64),
            ],
            b"textdata",
        );
        let try_parse = |data: &[u8]| {
            if let Ok(elf) = Elf::parse(data, MACHINE_X86_64) {
                elf.segments().for_each(drop);
                let _ = elf.interpreter();
                let _ = elf.program_headers_address();
            }
        };
        for len in 0..good.len() {
            try_parse(&good[..len]);
        }
        for position in 0..good.len() {
            for value in [0x00, 0x01, 0x7f, 0x80, 0xff] {
                let mut damaged = good.clone();
                damaged[position] = value;
                try_parse(&damaged);
            }
        }
    }
}
