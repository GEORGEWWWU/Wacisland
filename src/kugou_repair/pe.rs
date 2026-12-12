//! Minimal PE parser: only the section table, enough to answer
//! "which section does this file offset fall into" and "is it executable".
//!
//! Ported from the NPS `NpsMediaCdp` plugin (`Shared/PeImage.cs`).  The patch table
//! stores *file offsets*, and a file offset is only meaningful relative to the section
//! layout of the exact DLL.  Resolving the section table before writing lets every
//! write be checked against "the target is inside a section that is executable".
//!
//! Failure policy is the same as the C# original: a malformed file never panics, it
//! returns a short Chinese reason.

use std::io::{Read, Seek, SeekFrom};

/// `IMAGE_SCN_MEM_EXECUTE`.
const MEM_EXECUTE: u32 = 0x2000_0000;

/// Normal PE files have a handful of sections; the cap keeps a malformed header from
/// turning into a huge allocation / endless table read.
const MAX_SECTIONS: usize = 128;

/// Header reads are tiny; anything larger means the file is not a PE we understand.
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// One entry of the PE section table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeSection {
    pub name: String,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_pointer: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}

impl PeSection {
    pub(crate) fn is_executable(&self) -> bool {
        self.characteristics & MEM_EXECUTE != 0
    }

    pub(crate) fn has_raw_data(&self) -> bool {
        self.raw_size > 0 && self.raw_pointer > 0
    }

    /// File offset where this section's raw bytes start.
    pub(crate) fn file_start(&self) -> u64 {
        u64::from(self.raw_pointer)
    }

    /// File offset one past this section's raw bytes.
    pub(crate) fn file_end(&self) -> u64 {
        u64::from(self.raw_pointer) + u64::from(self.raw_size)
    }

    pub(crate) fn contains_file_offset(&self, offset: u64) -> bool {
        offset >= self.file_start() && offset < self.file_end()
    }
}

/// Section-table view of one PE file.
#[derive(Debug, Clone)]
pub(crate) struct PeImage {
    sections: Vec<PeSection>,
    is_64_bit: bool,
    /// Authenticode certificate table size; a byte patch invalidates it, this is only
    /// recorded for diagnostics.
    certificate_table_size: u32,
    file_length: u64,
}

impl PeImage {
    /// Parse a PE, or return a short Chinese reason.  Never panics and never throws
    /// (the C# version catches every exception, this one maps every I/O error).
    pub(crate) fn parse<R: Read + Seek>(reader: &mut R) -> Result<PeImage, String> {
        let file_length = reader
            .seek(SeekFrom::End(0))
            .map_err(|error| pe_error(&error.to_string()))?;

        let dos = read_at(reader, 0, 64, file_length)?;
        if dos[0] != b'M' || dos[1] != b'Z' {
            return Err("不是 PE 文件（缺 MZ）".to_string());
        }

        let lfanew = i32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]);
        if lfanew <= 0 || i64::from(lfanew) > file_length as i64 - 24 {
            return Err(format!("e_lfanew 越界（{lfanew}）"));
        }
        let lfanew = lfanew as u64;

        let signature = read_at(reader, lfanew, 4, file_length)?;
        if signature[0] != b'P' || signature[1] != b'E' || signature[2] != 0 || signature[3] != 0 {
            return Err("不是 PE 文件（缺 PE\\0\\0）".to_string());
        }

        let coff = read_at(reader, lfanew + 4, 20, file_length)?;
        let section_count = usize::from(u16::from_le_bytes([coff[2], coff[3]]));
        let optional_size = usize::from(u16::from_le_bytes([coff[16], coff[17]]));

        if section_count == 0 || section_count > MAX_SECTIONS {
            return Err(format!("节数量异常（{section_count}）"));
        }

        let optional_start = lfanew + 24;
        let optional = read_at(reader, optional_start, optional_size, file_length)?;
        if optional_size < 2 {
            return Err("可选头缺失".to_string());
        }

        let magic = u16::from_le_bytes([optional[0], optional[1]]);
        let is_64_bit = magic == 0x20B;
        if !is_64_bit && magic != 0x10B {
            return Err(format!("可选头 magic 不认识（0x{magic:X}）"));
        }

        // Data directory index 4 is the certificate table.  PE32 starts at 96, PE32+ at 112.
        let directory_start = if is_64_bit { 112 } else { 96 };
        let mut certificate_table_size = 0u32;
        if optional_size >= directory_start + 8 * 5 {
            let at = directory_start + 8 * 4 + 4;
            if at + 4 <= optional.len() {
                certificate_table_size = u32::from_le_bytes([
                    optional[at],
                    optional[at + 1],
                    optional[at + 2],
                    optional[at + 3],
                ]);
            }
        }

        let section_start = optional_start + optional_size as u64;
        let table = read_at(reader, section_start, 40 * section_count, file_length)?;

        let mut sections = Vec::with_capacity(section_count);
        for index in 0..section_count {
            let raw = &table[index * 40..(index + 1) * 40];
            let name = String::from_utf8_lossy(&raw[..8])
                .trim_end_matches('\0')
                .to_string();
            sections.push(PeSection {
                name,
                virtual_size: read_u32(raw, 8),
                virtual_address: read_u32(raw, 12),
                raw_size: read_u32(raw, 16),
                raw_pointer: read_u32(raw, 20),
                characteristics: read_u32(raw, 36),
            });
        }

        Ok(PeImage {
            sections,
            is_64_bit,
            certificate_table_size,
            file_length,
        })
    }

    pub(crate) fn is_64_bit(&self) -> bool {
        self.is_64_bit
    }

    pub(crate) fn has_certificate_table(&self) -> bool {
        self.certificate_table_size > 0
    }

    pub(crate) fn certificate_table_size(&self) -> u32 {
        self.certificate_table_size
    }

    pub(crate) fn file_length(&self) -> u64 {
        self.file_length
    }

    pub(crate) fn sections(&self) -> &[PeSection] {
        &self.sections
    }

    /// Sections that hold executable raw data — the only place a signature may match.
    pub(crate) fn executable_sections(&self) -> impl Iterator<Item = &PeSection> {
        self.sections
            .iter()
            .filter(|section| section.is_executable() && section.has_raw_data())
    }

    /// Section containing a file offset, if any.
    pub(crate) fn section_of(&self, file_offset: u64) -> Option<&PeSection> {
        self.sections
            .iter()
            .find(|section| section.contains_file_offset(file_offset))
    }

    /// File offset → RVA.  Reverse-engineering notes describe positions as RVAs, so
    /// diagnostics include one when a section is known.
    pub(crate) fn try_rva(&self, file_offset: u64) -> Option<u32> {
        let section = self.section_of(file_offset)?;
        let delta = file_offset - section.file_start();
        section.virtual_address.checked_add(delta as u32)
    }
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn pe_error(detail: &str) -> String {
    format!("PE 解析异常：{detail}")
}

/// Read exactly `count` bytes at `offset`; all failures become the C# `InvalidDataException`
/// message wrapped in `PE 解析异常：`, because the C# parser funnels every exception there.
fn read_at<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    count: usize,
    file_length: u64,
) -> Result<Vec<u8>, String> {
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > MAX_HEADER_BYTES {
        return Err(pe_error(&format!("头部读取过大（{count} 字节）")));
    }
    if offset > file_length || offset + count as u64 > file_length {
        return Err(pe_error("头部读取越界"));
    }

    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|error| pe_error(&error.to_string()))?;
    let mut buffer = vec![0u8; count];
    reader
        .read_exact(&mut buffer)
        .map_err(|error| pe_error(&format!("头部读取不足（{}）", error)))?;
    Ok(buffer)
}
