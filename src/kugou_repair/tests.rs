//! Unit tests that do not need a real KuGou installation.
//!
//! The real patch table is bound to file offsets around 0x58C63EB, which would need a
//! 93 MB fixture.  Everything below therefore runs the same code paths (PE parsing,
//! signature scanning, three-state classification, backup naming, write-time checks) on
//! small synthetic data with their own patch set — [`patch::PatchSet`] exists exactly so
//! the tables are injectable.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::patch::{
    backup_matches_original, hex_upper, inspect_path, inspect_stream, longest_fixed_run,
    validate_signatures, write_patches, CodeSignature, PatchEntry, PatchSet,
};
use super::pe::PeImage;
use super::PatchState;

// ---- synthetic PE ----

/// Fixed byte used by synthetic signatures (anything but zero works).
const FIXED: u8 = 0xCC;

const TEXT_START: u32 = 0x400;
const TEXT_SIZE: u32 = 0x1000;
const DATA_START: u32 = 0x1400;
const DATA_SIZE: u32 = 0x800;

const MEM_EXECUTE: u32 = 0x2000_0000;
const MEM_READ: u32 = 0x4000_0000;
const MEM_WRITE: u32 = 0x8000_0000;
const CNT_CODE: u32 = 0x20;
const CNT_INITIALIZED_DATA: u32 = 0x40;

struct SectionSpec {
    name: &'static str,
    raw_start: u32,
    raw_size: u32,
    characteristics: u32,
}

/// Build a minimal but valid PE32+ image with a DOS header, COFF header, optional header
/// (PE32+, 16 data directories) and the given section table.
fn build_pe(sections: &[SectionSpec]) -> Vec<u8> {
    let mut total = 0x400usize;
    for section in sections {
        total = total.max(section.raw_start as usize + section.raw_size as usize);
    }
    let mut data = vec![0u8; total];

    data[0] = b'M';
    data[1] = b'Z';
    data[0x3C..0x40].copy_from_slice(&0x80i32.to_le_bytes());

    let pe = 0x80usize;
    data[pe..pe + 4].copy_from_slice(b"PE\0\0");
    // COFF: machine | section count | timestamp | symbol ptr | symbol count | opt size | characteristics
    data[pe + 4..pe + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    data[pe + 6..pe + 8].copy_from_slice(&(sections.len() as u16).to_le_bytes());
    data[pe + 20..pe + 22].copy_from_slice(&0xF0u16.to_le_bytes());

    let optional = pe + 24;
    data[optional..optional + 2].copy_from_slice(&0x20Bu16.to_le_bytes());

    let table = optional + 0xF0;
    for (index, section) in sections.iter().enumerate() {
        let at = table + index * 40;
        let name = section.name.as_bytes();
        data[at..at + name.len().min(8)].copy_from_slice(&name[..name.len().min(8)]);
        if index == 0 {
            data[at + 8..at + 12].copy_from_slice(&0x1000u32.to_le_bytes());
            data[at + 12..at + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        }
        data[at + 16..at + 20].copy_from_slice(&section.raw_size.to_le_bytes());
        data[at + 20..at + 24].copy_from_slice(&section.raw_start.to_le_bytes());
        data[at + 36..at + 40].copy_from_slice(&section.characteristics.to_le_bytes());
    }

    data
}

fn executable_pe() -> Vec<u8> {
    build_pe(&[
        SectionSpec {
            name: ".text",
            raw_start: TEXT_START,
            raw_size: TEXT_SIZE,
            characteristics: MEM_EXECUTE | MEM_READ | CNT_CODE,
        },
        SectionSpec {
            name: ".data",
            raw_start: DATA_START,
            raw_size: DATA_SIZE,
            characteristics: MEM_READ | MEM_WRITE | CNT_INITIALIZED_DATA,
        },
    ])
}

// ---- synthetic patch set ----
//
// Two patch sites inside .text, covered by one signature.  The signature starts at 0x4F0
// and is 0x120 bytes long; the two sites sit at +0x10 and +0x110 inside it.

static TWO_ENTRIES: [PatchEntry; 2] = [
    PatchEntry {
        offset: 0x500,
        original: &[0x11, 0x22, 0x33],
        patched: &[0x99, 0x98, 0x97],
    },
    PatchEntry {
        offset: 0x600,
        original: &[0xAA, 0xBB],
        patched: &[0x90, 0x90],
    },
];

static TWO_REFERENCE: [u64; 2] = [0x500, 0x600];

fn make_signature(
    name: &'static str,
    reference_start: u64,
    pattern_length: usize,
    wildcards: &[(usize, usize)],
    entry_indexes: Vec<usize>,
) -> CodeSignature {
    let mut pattern = vec![Some(FIXED); pattern_length];
    for &(start, length) in wildcards {
        for slot in &mut pattern[start..start + length] {
            *slot = None;
        }
    }
    let indexes: &'static [usize] = Box::leak(entry_indexes.into_boxed_slice());
    CodeSignature {
        name,
        reference_start,
        entry_indexes: indexes,
        pattern: Box::leak(pattern.into_boxed_slice()),
    }
}

fn test_set() -> PatchSet {
    let signature = make_signature(
        "测试签名",
        0x4F0,
        0x120,
        &[(0x10, 3), (0x110, 2)],
        vec![0, 1],
    );
    let signatures: &'static [CodeSignature] = Box::leak(vec![signature].into_boxed_slice());
    PatchSet {
        entries: &TWO_ENTRIES,
        signatures,
        reference_offsets: &TWO_REFERENCE,
    }
}

fn paint(data: &mut [u8], start: usize, length: usize) {
    for byte in &mut data[start..start + length] {
        *byte = FIXED;
    }
}

fn put(data: &mut [u8], offset: usize, bytes: &[u8]) {
    data[offset..offset + bytes.len()].copy_from_slice(bytes);
}

fn paint_entries(data: &mut [u8], pattern_start: usize, patched: bool) {
    for entry in TWO_ENTRIES {
        let at = pattern_start + (entry.offset as usize - 0x4F0);
        let bytes = if patched {
            entry.patched
        } else {
            entry.original
        };
        put(data, at, bytes);
    }
}

// ---- PE parsing ----

#[test]
fn pe_parses_sections_and_file_offsets() {
    let data = executable_pe();
    let mut cursor = Cursor::new(data);
    let pe = PeImage::parse(&mut cursor).expect("synthetic PE must parse");

    assert_eq!(pe.sections().len(), 2);
    assert_eq!(
        pe.file_length(),
        u64::from(DATA_START) + u64::from(DATA_SIZE)
    );
    assert!(pe.is_64_bit());
    assert_eq!(pe.executable_sections().count(), 1);

    let text = pe.section_of(0x400).expect(".text starts at 0x400");
    assert_eq!(text.name, ".text");
    assert!(text.is_executable());
    assert_eq!(text.file_start(), 0x400);
    assert_eq!(text.file_end(), 0x1400);

    let inside = pe.section_of(0x13FF).expect("last .text byte");
    assert_eq!(inside.name, ".text");

    let data_section = pe.section_of(0x1400).expect(".data starts at 0x1400");
    assert_eq!(data_section.name, ".data");
    assert!(!data_section.is_executable());

    assert_eq!(
        pe.section_of(0x1BFF).map(|s| s.name.as_str()),
        Some(".data")
    );
    assert!(pe.section_of(0x1C00).is_none());

    // File offset 0x500 is 0x100 bytes into .text, whose RVA starts at 0x1000.
    assert_eq!(pe.try_rva(0x500), Some(0x1100));
    assert_eq!(pe.try_rva(0x1C00), None);
}

#[test]
fn pe_rejects_malformed_headers() {
    let mut no_mz = executable_pe();
    no_mz[0] = 0;
    let error = PeImage::parse(&mut Cursor::new(no_mz)).unwrap_err();
    assert!(error.contains("缺 MZ"), "{error}");

    let mut bad_lfanew = executable_pe();
    bad_lfanew[0x3C..0x40].copy_from_slice(&0x7FFF_FFFFi32.to_le_bytes());
    let error = PeImage::parse(&mut Cursor::new(bad_lfanew)).unwrap_err();
    assert!(error.contains("e_lfanew 越界"), "{error}");

    let mut bad_signature = executable_pe();
    bad_signature[0x80] = b'X';
    let error = PeImage::parse(&mut Cursor::new(bad_signature)).unwrap_err();
    assert!(error.contains("缺 PE"), "{error}");
}

// ---- three-state classification ----

#[test]
fn reference_offsets_original_is_original() {
    let mut data = executable_pe();
    paint(&mut data, 0x4F0, 0x120);
    paint_entries(&mut data, 0x4F0, false);

    let check = inspect_stream(&mut Cursor::new(data), &test_set());
    assert_eq!(check.state, PatchState::Original);
    assert_eq!(check.detail, "");
    assert_eq!(check.offsets, Some(vec![0x500, 0x600]));
}

#[test]
fn reference_offsets_patched_is_patched() {
    let mut data = executable_pe();
    paint(&mut data, 0x4F0, 0x120);
    paint_entries(&mut data, 0x4F0, true);

    let check = inspect_stream(&mut Cursor::new(data), &test_set());
    assert_eq!(check.state, PatchState::Patched);
    assert_eq!(check.offsets, Some(vec![0x500, 0x600]));
}

#[test]
fn unknown_bytes_are_rejected_not_rewritten() {
    let mut data = executable_pe();
    paint(&mut data, 0x4F0, 0x120);
    paint_entries(&mut data, 0x4F0, false);
    put(&mut data, 0x600, &[0xDE, 0xAD]);

    let check = inspect_stream(&mut Cursor::new(data), &test_set());
    assert_eq!(check.state, PatchState::UnknownVersion);
    assert!(check.offsets.is_none());
    // The failure reason carries the actual bytes, uppercase like Convert.ToHexString.
    assert!(check.detail.contains("DEAD"), "{}", check.detail);
    assert!(
        check.detail.contains("既非原版也非补丁态"),
        "{}",
        check.detail
    );
    assert!(
        check.detail.contains("按代码签名重定位之后的位置"),
        "{}",
        check.detail
    );
}

#[test]
fn short_file_reports_out_of_range() {
    // 0x500 bytes is one byte short of the first reference offset's end (0x500 + 3).
    let mut data = executable_pe();
    data.truncate(0x500);

    let check = inspect_stream(&mut Cursor::new(data), &test_set());
    assert_eq!(check.state, PatchState::UnknownVersion);
    assert!(check.detail.contains("已超出文件范围"), "{}", check.detail);
}

#[test]
fn missing_file_is_unreadable() {
    let path = temp_path("missing");
    let check = inspect_path(&path);
    assert_eq!(check.state, PatchState::Unreadable);
    assert!(check.detail.contains("打开文件失败"), "{}", check.detail);
    assert!(check.offsets.is_none());
}

#[test]
fn unreadable_via_short_stream_is_reported_honestly() {
    // A file that disappears between open and read is Unreadable at the path level; the
    // stream-level equivalent is a file that cannot even report its length.
    struct Failing;
    impl std::io::Read for Failing {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(std::io::ErrorKind::Other, "boom"))
        }
    }
    impl std::io::Seek for Failing {
        fn seek(&mut self, _pos: std::io::SeekFrom) -> std::io::Result<u64> {
            Err(std::io::Error::new(std::io::ErrorKind::Other, "boom"))
        }
    }

    let check = inspect_stream(&mut Failing, &test_set());
    assert_eq!(check.state, PatchState::Unreadable);
    assert!(
        check.detail.contains("读取文件长度失败"),
        "{}",
        check.detail
    );
}

// ---- signature relocation ----

#[test]
fn signature_relocates_reference_offsets() {
    let mut data = executable_pe();
    paint(&mut data, 0x700, 0x120);
    paint_entries(&mut data, 0x700, false);

    let check = inspect_stream(&mut Cursor::new(data), &test_set());
    assert_eq!(check.state, PatchState::Original);
    assert_eq!(check.offsets, Some(vec![0x710, 0x810]));
    assert!(
        check.detail.contains("已按代码签名重定位"),
        "{}",
        check.detail
    );
    assert!(check.detail.contains("0x500 → 0x710"), "{}", check.detail);
}

#[test]
fn signature_relocation_keeps_patched_state() {
    let mut data = executable_pe();
    paint(&mut data, 0x700, 0x120);
    paint_entries(&mut data, 0x700, true);

    let check = inspect_stream(&mut Cursor::new(data), &test_set());
    assert_eq!(check.state, PatchState::Patched);
    assert_eq!(check.offsets, Some(vec![0x710, 0x810]));
}

#[test]
fn duplicate_signature_hits_are_refused() {
    let mut data = executable_pe();
    paint(&mut data, 0x700, 0x120);
    paint_entries(&mut data, 0x700, false);
    // A second copy of the same code: relocating is ambiguous, so nothing may be written.
    paint(&mut data, 0x900, 0x120);
    paint_entries(&mut data, 0x900, false);

    let check = inspect_stream(&mut Cursor::new(data), &test_set());
    assert_eq!(check.state, PatchState::UnknownVersion);
    assert!(check.detail.contains("命中多处"), "{}", check.detail);
}

#[test]
fn missing_signature_is_refused() {
    // Reference offsets hold unknown bytes and the code signature is nowhere in .text.
    let data = executable_pe();

    let check = inspect_stream(&mut Cursor::new(data), &test_set());
    assert_eq!(check.state, PatchState::UnknownVersion);
    assert!(
        check.detail.contains("在可执行节里没有命中"),
        "{}",
        check.detail
    );
}

#[test]
fn malformed_signature_table_is_refused() {
    // A wildcard that does not belong to any patch makes the whole table untrustworthy.
    let signature = make_signature("坏签名", 0x4F0, 0x20, &[(0, 1)], vec![0]);
    let signatures: &'static [CodeSignature] = Box::leak(vec![signature].into_boxed_slice());
    let set = PatchSet {
        entries: &TWO_ENTRIES,
        signatures,
        reference_offsets: &TWO_REFERENCE,
    };

    assert!(!validate_signatures(&set).is_empty());

    let mut data = executable_pe();
    paint(&mut data, 0x4F0, 0x120);
    paint_entries(&mut data, 0x4F0, false);

    let check = inspect_stream(&mut Cursor::new(data), &set);
    assert_eq!(check.state, PatchState::UnknownVersion);
    assert!(
        check.detail.contains("内置代码签名自检未通过"),
        "{}",
        check.detail
    );
}

#[test]
fn signature_pattern_must_cover_declared_entries() {
    // Pattern too short to hold the patch site: the static self-check must say so.
    let signature = make_signature("太短", 0x4F0, 0x10, &[], vec![0]);
    let signatures: &'static [CodeSignature] = Box::leak(vec![signature].into_boxed_slice());
    let set = PatchSet {
        entries: &TWO_ENTRIES,
        signatures,
        reference_offsets: &TWO_REFERENCE,
    };
    assert!(validate_signatures(&set).contains("装不下 Patch1"));
}

// ---- writing ----

#[test]
fn write_patches_rewrites_only_the_nine_sites() {
    let path = temp_path("write_ok");
    let entries: &'static [PatchEntry] = Box::leak(
        vec![
            PatchEntry {
                offset: 0x100,
                original: &[0x11, 0x22, 0x33],
                patched: &[0x99, 0x98, 0x97],
            },
            PatchEntry {
                offset: 0x200,
                original: &[0xAA, 0xBB],
                patched: &[0x90, 0x90],
            },
        ]
        .into_boxed_slice(),
    );

    let mut original = vec![0u8; 0x400];
    put(&mut original, 0x100, &[0x11, 0x22, 0x33]);
    put(&mut original, 0x200, &[0xAA, 0xBB]);
    std::fs::write(&path, &original).expect("write fixture");

    write_patches(&path, entries, &[0x100, 0x200]).expect("patch write must succeed");

    let written = std::fs::read(&path).expect("read back");
    assert_eq!(&written[0x100..0x103], &[0x99, 0x98, 0x97]);
    assert_eq!(&written[0x200..0x202], &[0x90, 0x90]);
    // Everything else is untouched.
    assert_eq!(&written[..0x100], &original[..0x100]);
    assert_eq!(&written[0x103..0x200], &original[0x103..0x200]);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn write_patches_refuses_unknown_current_bytes() {
    let path = temp_path("write_unknown");
    let entries: &'static [PatchEntry] = Box::leak(
        vec![PatchEntry {
            offset: 0x100,
            original: &[0x11, 0x22, 0x33],
            patched: &[0x99, 0x98, 0x97],
        }]
        .into_boxed_slice(),
    );

    let mut original = vec![0u8; 0x200];
    put(&mut original, 0x100, &[0xDE, 0xAD, 0xBE]);
    std::fs::write(&path, &original).expect("write fixture");

    let error = write_patches(&path, entries, &[0x100]).unwrap_err();
    assert!(error.contains("写前校验失败"), "{error}");
    assert!(error.contains("DEADBE"), "{error}");

    // Nothing was written.
    let after = std::fs::read(&path).expect("read back");
    assert_eq!(&after[0x100..0x103], &[0xDE, 0xAD, 0xBE]);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn write_patches_reports_missing_file() {
    let path = temp_path("write_missing");
    let entries: &'static [PatchEntry] = Box::leak(
        vec![PatchEntry {
            offset: 0x100,
            original: &[0x11],
            patched: &[0x99],
        }]
        .into_boxed_slice(),
    );

    let error = write_patches(&path, entries, &[0x100]).unwrap_err();
    assert!(error.contains("无法以独占读写打开"), "{error}");
}

#[test]
fn backup_must_hold_original_bytes() {
    let original_path = temp_path("backup_original");
    let patched_path = temp_path("backup_patched");

    let entries: &'static [PatchEntry] = Box::leak(
        vec![
            PatchEntry {
                offset: 0x100,
                original: &[0x11, 0x22, 0x33],
                patched: &[0x99, 0x98, 0x97],
            },
            PatchEntry {
                offset: 0x200,
                original: &[0xAA, 0xBB],
                patched: &[0x90, 0x90],
            },
        ]
        .into_boxed_slice(),
    );

    let mut original = vec![0u8; 0x400];
    put(&mut original, 0x100, &[0x11, 0x22, 0x33]);
    put(&mut original, 0x200, &[0xAA, 0xBB]);
    std::fs::write(&original_path, &original).expect("write original fixture");
    backup_matches_original(&original_path, entries, &[0x100, 0x200])
        .expect("original bytes must validate");

    let mut patched = original.clone();
    put(&mut patched, 0x200, &[0x90, 0x90]);
    std::fs::write(&patched_path, &patched).expect("write patched fixture");
    let error = backup_matches_original(&patched_path, entries, &[0x100, 0x200]).unwrap_err();
    assert!(error.contains("不是原版字节"), "{error}");

    let _ = std::fs::remove_file(&original_path);
    let _ = std::fs::remove_file(&patched_path);
}

// ---- small helpers ----

#[test]
fn hex_and_fixed_run_helpers() {
    assert_eq!(hex_upper(&[0x0F, 0xA0, 0x00]), "0FA000");
    assert_eq!(
        longest_fixed_run(&[Some(1), Some(2), None, Some(3)]),
        Some((0, 2))
    );
    assert_eq!(longest_fixed_run(&[None, None]), None);
}

fn temp_path(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "wacisland_kugou_test_{}_{tag}_{count}_{nanos}.bin",
        std::process::id()
    ))
}
