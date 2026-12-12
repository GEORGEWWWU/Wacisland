//! The nine `libcef.dll` byte patches, their code signatures, and the two-level
//! locator that decides whether a given DLL is safe to touch.
//!
//! Ported verbatim from the NPS `NpsMediaCdp` plugin (`Shared/LibcefPatch.cs`), which in
//! turn translated the offsets/bytes from `VTB-LINK/Metabox-Nexus-PlayerCap`
//! (`player/kugou/watchdog/watchdog.go`, MIT, Copyright (c) 2026 VTB-LINK).  The byte
//! tables below are the same numbers; the code signatures and the PE validation were
//! added by the NPS plugin and are ported here too.
//!
//! Two-level location:
//!   1. the reference offsets (known version) — cheap, no PE parse, no scan;
//!   2. code-signature relocation — parse the PE, scan only executable sections,
//!      require exactly one match per signature, and require every relocated offset to
//!      still be either original or patched **and** inside an executable section.
//!
//! If neither holds the answer is "version unknown" and nothing is written.  Writing
//! 145 MB of DLL at a guessed offset is how "KuGou no longer starts" happens.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::pe::PeImage;
use super::PatchState;

/// Version the patch table was taken from (`KuGou.exe` 20.1.22.27795, which ships CEF
/// 89.20.0).  Informational only — the byte fingerprint, not the version string, is the
/// gate.
pub(crate) const KNOWN_VERSION: &str = "20.1.22.27795";

/// Backup suffix.  It sits next to the DLL so a human can find it at a glance.
pub(crate) const BACKUP_SUFFIX: &str = ".npsmediacdp.bak";

/// Scan chunk: large enough to amortise seeks, small enough not to hold a big buffer.
const SCAN_CHUNK: usize = 1 << 22;

/// One patch site: disk offset plus the original and patched byte strings.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PatchEntry {
    pub offset: u64,
    pub original: &'static [u8],
    pub patched: &'static [u8],
}

impl PatchEntry {
    pub(crate) fn len(&self) -> usize {
        self.patched.len()
    }
}

/// The nine sites.  Offsets/bytes are unchanged from the C# port.
#[rustfmt::skip]
pub(crate) const ENTRIES: [PatchEntry; 9] = [
    // P1 force the init port to 12233
    PatchEntry { offset: 0x58C63EB, original: &[0xC7, 0x06, 0xAA, 0xAA, 0xAA, 0xAA], patched: &[0xC7, 0x06, 0xC9, 0x2F, 0x00, 0x00] },
    // P4 NOP out CALL sub_1827619B0
    PatchEntry { offset: 0x58C6415, original: &[0xE8, 0x96, 0xA9, 0xE9, 0xFC], patched: &[0x90, 0x90, 0x90, 0x90, 0x90] },
    // P2 NOP out ja (port range check)
    PatchEntry { offset: 0x58C6420, original: &[0x0F, 0x87, 0x96, 0x01, 0x00, 0x00], patched: &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90] },
    // P3 NOP out jz (parse success check)
    PatchEntry { offset: 0x58C6428, original: &[0x0F, 0x84, 0x8E, 0x01, 0x00, 0x00], patched: &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90] },
    // P5 child process command line port = 12233
    PatchEntry { offset: 0x4BC180E, original: &[0x8B, 0x95, 0x7C, 0x01, 0x00, 0x00], patched: &[0xBA, 0xC9, 0x2F, 0x00, 0x00, 0x90] },
    // P6 NOP out jz (DevTools launch skipped)
    PatchEntry { offset: 0x4BEDE41, original: &[0x0F, 0x84, 0x70, 0x01, 0x00, 0x00], patched: &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90] },
    // P7 force the port inside the DevTools function
    PatchEntry { offset: 0x4BEDE4C, original: &[0x41, 0xC7, 0x07, 0xAA, 0xAA, 0xAA, 0xAA], patched: &[0x41, 0xC7, 0x07, 0xC9, 0x2F, 0x00, 0x00] },
    // P8 NOP out the parse CALL
    PatchEntry { offset: 0x4BEDEB5, original: &[0xE8, 0xF6, 0x2E, 0xB7, 0xFD], patched: &[0x90, 0x90, 0x90, 0x90, 0x90] },
    // P9 NOP out cmovz
    PatchEntry { offset: 0x4BEDED0, original: &[0x0F, 0x44, 0xDA], patched: &[0x90, 0x90, 0x90] },
];

/// The offsets of the known (reference) version.
pub(crate) const REFERENCE_OFFSETS: [u64; 9] = [
    0x58C63EB, 0x58C6415, 0x58C6420, 0x58C6428, 0x4BC180E, 0x4BEDE41, 0x4BEDE4C, 0x4BEDEB5,
    0x4BEDED0,
];

/// A code signature: bytes of a known build (with wildcards), plus which patch sites it
/// covers.  Wildcards are exactly the patch ranges — original and patched bytes differ
/// there, so they cannot be part of the fingerprint.
#[derive(Debug, Clone)]
pub(crate) struct CodeSignature {
    pub name: &'static str,
    pub reference_start: u64,
    pub entry_indexes: &'static [usize],
    pub pattern: &'static [Option<u8>],
}

/// Three signatures cover the P1/P4/P2/P3 cluster, the P6/P7/P8/P9 cluster, and P5.
/// Each one matches exactly once in the 145 MB DLL (a static self-check verifies the
/// wildcard layout, see [`validate_signatures`]).
#[rustfmt::skip]
pub(crate) const SIGNATURES: [CodeSignature; 3] = [
    CodeSignature {
        name: "端口初始化簇",
        reference_start: 0x58C63E0,
        entry_indexes: &[0, 1, 2, 3],
        pattern: &[
            Some(0x57), Some(0xE5), Some(0xFC), Some(0x48), Some(0x8D), Some(0xB4), Some(0x24), Some(0x2C), Some(0x01), Some(0x00), Some(0x00), None, None, None, None, None,
            None, Some(0x0F), Some(0xB6), Some(0x43), Some(0x17), Some(0x84), Some(0xC0), Some(0x48), Some(0x8B), Some(0x13), Some(0x48), Some(0x0F), Some(0x49), Some(0xD3), Some(0x48), Some(0x8D),
            Some(0x8C), Some(0x24), Some(0x18), Some(0x01), Some(0x00), Some(0x00), Some(0x48), Some(0x89), Some(0x11), Some(0x48), Some(0x0F), Some(0x48), Some(0x43), Some(0x08), Some(0x48), Some(0x89),
            Some(0x41), Some(0x08), Some(0x48), Some(0x89), Some(0xF2), None, None, None, None, None, Some(0x81), Some(0x3E), Some(0xFE), Some(0xFF), Some(0x00), Some(0x00),
            None, None, None, None, None, None, Some(0x84), Some(0xC0), None, None, None, None, None, None, Some(0x48), Some(0x8D),
            Some(0x8C), Some(0x24), Some(0x00), Some(0x01), Some(0x00), Some(0x00), Some(0x4C), Some(0x89),
        ],
    },
    CodeSignature {
        name: "DevTools 簇",
        reference_start: 0x4BEDE30,
        entry_indexes: &[5, 6, 7, 8],
        pattern: &[
            Some(0x2C), Some(0x3E), Some(0x8A), Some(0x02), Some(0x48), Some(0x89), Some(0xC1), Some(0x48), Some(0x89), Some(0xDA), Some(0xE8), Some(0x11), Some(0xDD), Some(0xB2), Some(0xFD), Some(0x84),
            Some(0xC0), None, None, None, None, None, None, Some(0x4C), Some(0x8D), Some(0x7C), Some(0x24), Some(0x7C), None, None, None, None,
            None, None, None, Some(0x48), Some(0xB8), Some(0xAA), Some(0xAA), Some(0xAA), Some(0xAA), Some(0xAA), Some(0xAA), Some(0xAA), Some(0xAA), Some(0x48), Some(0x8D), Some(0x7C),
            Some(0x24), Some(0x60), Some(0x48), Some(0x89), Some(0x47), Some(0x10), Some(0x0F), Some(0x28), Some(0x05), Some(0xC3), Some(0x35), Some(0x70), Some(0x02), Some(0x0F), Some(0x29), Some(0x07),
            Some(0x4C), Some(0x8D), Some(0x64), Some(0x24), Some(0x38), Some(0x49), Some(0x89), Some(0x1C), Some(0x24), Some(0x48), Some(0x89), Some(0xD9), Some(0xE8), Some(0xAF), Some(0x36), Some(0x6D),
            Some(0x02), Some(0x49), Some(0x89), Some(0x44), Some(0x24), Some(0x08), Some(0x48), Some(0x89), Some(0xF1), Some(0x48), Some(0x89), Some(0xFA), Some(0x4D), Some(0x89), Some(0xE0), Some(0xE8),
            Some(0x2C), Some(0xDD), Some(0xB2), Some(0xFD), Some(0x0F), Some(0xB6), Some(0x47), Some(0x17), Some(0x84), Some(0xC0), Some(0x48), Some(0x8B), Some(0x17), Some(0x48), Some(0x0F), Some(0x49),
            Some(0xD7), Some(0x48), Some(0x8D), Some(0x4C), Some(0x24), Some(0x50), Some(0x48), Some(0x89), Some(0x11), Some(0x48), Some(0x0F), Some(0x48), Some(0x47), Some(0x08), Some(0x48), Some(0x89),
            Some(0x41), Some(0x08), Some(0x4C), Some(0x89), Some(0xFA), None, None, None, None, None, Some(0x41), Some(0x8B), Some(0x1F), Some(0x8D), Some(0x8B), Some(0x00),
            Some(0xFC), Some(0xFF), Some(0xFF), Some(0x31), Some(0xD2), Some(0x81), Some(0xF9), Some(0xFF), Some(0xFB), Some(0x00), Some(0x00), Some(0x0F), Some(0x43), Some(0xDA), Some(0x84), Some(0xC0),
            None, None, None, Some(0x80), Some(0x7F), Some(0x17), Some(0x00), Some(0x79), Some(0x0A), Some(0x48), Some(0x8B), Some(0x4C), Some(0x24), Some(0x60), Some(0xE8), Some(0x9D),
        ],
    },
    CodeSignature {
        name: "子进程命令行",
        reference_start: 0x4BC17F0,
        entry_indexes: &[4],
        pattern: &[
            Some(0x48), Some(0x8B), Some(0x4C), Some(0x24), Some(0x60), Some(0xE8), Some(0x86), Some(0x22), Some(0x6D), Some(0x02), Some(0x48), Some(0x8D), Some(0x4C), Some(0x24), Some(0x48), Some(0x4C),
            Some(0x89), Some(0x39), Some(0xE8), Some(0xF9), Some(0x15), Some(0x44), Some(0xFB), Some(0x48), Some(0x8B), Some(0xAE), Some(0x90), Some(0x00), Some(0x00), Some(0x00), None, None,
            None, None, None, None, Some(0x8D), Some(0x82), Some(0x00), Some(0xFC), Some(0xFF), Some(0xFF), Some(0x3D), Some(0xFF), Some(0xFB), Some(0x00), Some(0x00), Some(0x77),
            Some(0x57), Some(0x48), Some(0x8D), Some(0x5C), Some(0x24), Some(0x60), Some(0x48), Some(0x89), Some(0xD9), Some(0xE8), Some(0x12), Some(0xE7), Some(0xB9), Some(0xFD), Some(0x48), Some(0x8D),
        ],
    },
];

/// One byte-fingerprint domain: the patch table, the signatures that relocate it, and
/// the reference offsets.  The real module uses [`real_set`]; tests build small synthetic
/// sets so the whole inspect path can be exercised without a 145 MB DLL.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PatchSet {
    pub entries: &'static [PatchEntry],
    pub signatures: &'static [CodeSignature],
    pub reference_offsets: &'static [u64],
}

/// The real KuGou `libcef.dll` patch set.
pub(crate) fn real_set() -> PatchSet {
    PatchSet {
        entries: &ENTRIES,
        signatures: &SIGNATURES,
        reference_offsets: &REFERENCE_OFFSETS,
    }
}

/// What one fingerprint check concluded.
#[derive(Debug, Clone)]
pub(crate) struct CheckResult {
    pub state: PatchState,
    pub detail: String,
    /// The offsets that were actually used for the verdict.  Writing **must** use these
    /// (relocated offsets when the reference ones did not hold), never the table
    /// constants directly.
    pub offsets: Option<Vec<u64>>,
}

impl CheckResult {
    fn unreadable(detail: String) -> Self {
        CheckResult {
            state: PatchState::Unreadable,
            detail,
            offsets: None,
        }
    }

    fn unknown(detail: String) -> Self {
        CheckResult {
            state: PatchState::UnknownVersion,
            detail,
            offsets: None,
        }
    }

    fn classified(all_patched: bool, detail: String, offsets: Vec<u64>) -> Self {
        CheckResult {
            state: if all_patched {
                PatchState::Patched
            } else {
                PatchState::Original
            },
            detail,
            offsets: Some(offsets),
        }
    }
}

/// `<libcef>.npsmediacdp.bak` — a plain string append, exactly like the C# original
/// (not an extension replacement).
pub(crate) fn backup_path_for(libcef_path: &Path) -> PathBuf {
    let mut name = libcef_path.as_os_str().to_os_string();
    name.push(BACKUP_SUFFIX);
    PathBuf::from(name)
}

/// Check a DLL on disk.  Open/read failures are `Unreadable`; a fingerprint we do not
/// recognise is `UnknownVersion`.
pub(crate) fn inspect_path(libcef_path: &Path) -> CheckResult {
    // Same order as the C# original: the static signature self-check runs before the file
    // is even opened, because a broken signature table makes any verdict untrustworthy.
    let pattern_error = validate_signatures(&real_set());
    if !pattern_error.is_empty() {
        return CheckResult::unknown(format!(
            "内置代码签名自检未通过（{pattern_error}），为安全起见拒绝任何写入"
        ));
    }

    let mut file = match File::open(libcef_path) {
        Ok(file) => file,
        Err(error) => return CheckResult::unreadable(format!("打开文件失败：{error}")),
    };
    inspect_stream(&mut file, &real_set())
}

/// Core fingerprint check over any seekable stream (file or in-memory test buffer).
pub(crate) fn inspect_stream<R: Read + Seek>(reader: &mut R, set: &PatchSet) -> CheckResult {
    let pattern_error = validate_signatures(set);
    if !pattern_error.is_empty() {
        return CheckResult::unknown(format!(
            "内置代码签名自检未通过（{pattern_error}），为安全起见拒绝任何写入"
        ));
    }

    let file_length = match reader.seek(SeekFrom::End(0)) {
        Ok(length) => length,
        Err(error) => return CheckResult::unreadable(format!("读取文件长度失败：{error}")),
    };

    // ① reference offsets — the known version takes this path and nothing else happens.
    let reference = set.reference_offsets.to_vec();
    match first_miss(reader, set.entries, &reference, file_length) {
        Ok(all_patched) => {
            return CheckResult::classified(all_patched, String::new(), reference);
        }
        Err(direct_miss) => {
            // ② reference offsets did not hold: the same CEF baseline may have shifted the
            // code.  Parse the PE and relocate by code signature.
            let pe = match PeImage::parse(reader) {
                Ok(pe) => pe,
                Err(pe_error) => {
                    return CheckResult::unknown(format!(
                        "{direct_miss}；按代码签名重定位也做不了（{pe_error}）"
                    ));
                }
            };

            crate::logger::info(
                "KUGOU",
                &format!(
                    "libcef.dll 节表：{} 位 / {} 个节 / 文件 {} 字节 / 证书表 {} 字节",
                    if pe.is_64_bit() { "64" } else { "32" },
                    pe.sections().len(),
                    pe.file_length(),
                    pe.certificate_table_size()
                ),
            );

            let located = match locate_by_signature(reader, &pe, set, file_length) {
                Ok(located) => located,
                Err(locate_detail) => {
                    return CheckResult::unknown(format!("{direct_miss}；{locate_detail}"));
                }
            };

            // The relocated offsets go through the same three-state check: a signature
            // that matched similar code shows up here.
            match first_miss(reader, set.entries, &located, file_length) {
                Err(sig_miss) => {
                    CheckResult::unknown(format!("{sig_miss}（这是按代码签名重定位之后的位置）"))
                }
                Ok(all_patched) => {
                    let detail = format!(
                        "已按代码签名重定位（偏移与已知版本不同：0x{:X} → 0x{:X}）",
                        reference.first().copied().unwrap_or(0),
                        located.first().copied().unwrap_or(0)
                    );
                    if let Some(rva) = located.first().and_then(|offset| pe.try_rva(*offset)) {
                        crate::logger::info(
                            "KUGOU",
                            &format!(
                                "按代码签名重定位成功：首个补丁文件偏移 0x{:X}（RVA 0x{rva:X}）",
                                located.first().copied().unwrap_or(0)
                            ),
                        );
                    }
                    CheckResult::classified(all_patched, detail, located)
                }
            }
        }
    }
}

/// Three-state check of every site.  Returns the first "neither original nor patched"
/// reason; `all_patched` reports whether all sites are already patched.
pub(crate) fn first_miss<R: Read + Seek>(
    reader: &mut R,
    entries: &[PatchEntry],
    offsets: &[u64],
    file_length: u64,
) -> Result<bool, String> {
    let mut all_patched = true;
    let mut buffer = vec![0u8; 16];

    for (index, entry) in entries.iter().enumerate() {
        let Some(&offset) = offsets.get(index) else {
            return Err(format!("Patch{} 缺少偏移（偏移表不完整）", index + 1));
        };
        let length = entry.len();

        if offset + length as u64 > file_length {
            return Err(format!(
                "Patch{} (0x{offset:X}) 已超出文件范围（文件 {file_length} 字节）",
                index + 1
            ));
        }

        let current = &mut buffer[..length];
        if read_at_exact(reader, offset, current).is_err() {
            return Err(format!(
                "Patch{} (0x{offset:X}) 读取不足（期望 {length} 字节）",
                index + 1
            ));
        }

        let is_patched = current == entry.patched;
        if !is_patched {
            all_patched = false;
        }
        if !is_patched && current != entry.original {
            return Err(format!(
                "Patch{} (0x{offset:X}) 既非原版也非补丁态：{}",
                index + 1,
                hex_upper(current)
            ));
        }
    }

    Ok(all_patched)
}

// ---- relocation by code signature ----

fn locate_by_signature<R: Read + Seek>(
    reader: &mut R,
    pe: &PeImage,
    set: &PatchSet,
    file_length: u64,
) -> Result<Vec<u64>, String> {
    if pe.executable_sections().next().is_none() {
        return Err("PE 里没有可执行节，无法按签名定位".to_string());
    }

    let mut found = vec![0i64; set.entries.len()];
    let mut covered = vec![false; set.entries.len()];

    for signature in set.signatures {
        let match_start = try_scan_unique(reader, pe, signature.pattern, file_length)
            .map_err(|reason| format!("签名「{}」{reason}", signature.name))?;
        let match_start = match_start as i64;

        for &index in signature.entry_indexes {
            let Some(entry) = set.entries.get(index) else {
                return Err(format!(
                    "签名「{}」引用了不存在的 Patch{}",
                    signature.name,
                    index + 1
                ));
            };
            found[index] = match_start + (entry.offset as i64 - signature.reference_start as i64);
            covered[index] = true;
        }
    }

    for (index, is_covered) in covered.iter().enumerate() {
        if !is_covered {
            return Err(format!(
                "Patch{} 没有被任何签名覆盖（签名表不完整）",
                index + 1
            ));
        }
    }

    // Every landing site must be inside an executable section — this check is the whole
    // point of parsing the PE.
    for (index, &offset) in found.iter().enumerate() {
        let section = if offset < 0 {
            None
        } else {
            pe.section_of(offset as u64)
        };
        match section {
            None => {
                return Err(format!(
                    "重定位得到的 Patch{} (0x{offset:X}) 不在任何节内",
                    index + 1
                ));
            }
            Some(section) if !section.is_executable() => {
                return Err(format!(
                    "重定位得到的 Patch{} (0x{offset:X}) 落在非可执行节「{}」里",
                    index + 1,
                    section.name
                ));
            }
            Some(_) => {}
        }
    }

    Ok(found.into_iter().map(|offset| offset as u64).collect())
}

/// Scan **executable sections** for the signature and require a unique hit in the whole
/// file.  Multiple hits and zero hits both fail.
fn try_scan_unique<R: Read + Seek>(
    reader: &mut R,
    pe: &PeImage,
    pattern: &[Option<u8>],
    file_length: u64,
) -> Result<u64, String> {
    let Some((needle_start, needle_length)) = longest_fixed_run(pattern) else {
        return Err("没有足够长的固定字节段（签名太弱，容易误命中）".to_string());
    };
    if needle_length < 8 {
        return Err("没有足够长的固定字节段（签名太弱，容易误命中）".to_string());
    }

    let needle: Vec<u8> = pattern[needle_start..needle_start + needle_length]
        .iter()
        .map(|byte| byte.expect("fixed run only contains fixed bytes"))
        .collect();

    // Read `pattern.len() - 1` extra bytes: a hit starting inside this chunk is then
    // always complete in the buffer, so cross-chunk hits are neither missed nor counted
    // twice by the next chunk.
    let overlap = pattern.len() - 1;
    let mut buffer = vec![0u8; SCAN_CHUNK + overlap];
    let mut hits = 0usize;
    let mut match_offset: i64 = -1;

    for section in pe.executable_sections() {
        let section_end = section.file_end().min(file_length);
        let mut position = section.file_start();

        while position < section_end {
            let want = ((SCAN_CHUNK + overlap) as u64).min(section_end - position) as usize;
            if want == 0 {
                break;
            }

            read_at_exact(reader, position, &mut buffer[..want])
                .map_err(|_| format!("读取节「{}」失败", section.name))?;
            let span = &buffer[..want];

            let mut at = 0usize;
            while let Some(relative) = find_subslice(&span[at..], &needle) {
                let needle_position = at + relative;
                at = needle_position + 1;

                let base = position as i64 + needle_position as i64 - needle_start as i64;
                if base < position as i64 {
                    continue; // already counted by the previous chunk
                }
                if base + pattern.len() as i64 > position as i64 + want as i64 {
                    continue; // does not fit this chunk; the next one will see it
                }
                if base + pattern.len() as i64 > section_end as i64 {
                    continue;
                }
                if !matches_at(span, (base - position as i64) as usize, pattern) {
                    continue;
                }

                hits += 1;
                match_offset = base;
                if hits > 1 {
                    return Err(format!(
                        "命中多处（至少 0x{match_offset:X} 与更早一处），无法确定该改哪一处"
                    ));
                }
            }

            position += SCAN_CHUNK as u64;
        }
    }

    if hits == 0 {
        return Err("在可执行节里没有命中（代码与已知版本不同）".to_string());
    }

    Ok(match_offset as u64)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn matches_at(buffer: &[u8], at: usize, pattern: &[Option<u8>]) -> bool {
    if at + pattern.len() > buffer.len() {
        return false;
    }
    pattern
        .iter()
        .enumerate()
        .all(|(index, expected)| expected.map_or(true, |byte| buffer[at + index] == byte))
}

/// Longest run of non-wildcard bytes; used as a coarse needle for the scan.
pub(crate) fn longest_fixed_run(pattern: &[Option<u8>]) -> Option<(usize, usize)> {
    let mut best = (0usize, 0usize);
    let mut current_start = 0usize;
    let mut current_length = 0usize;

    for (index, byte) in pattern.iter().enumerate() {
        if byte.is_none() {
            if current_length > best.1 {
                best = (current_start, current_length);
            }
            current_length = 0;
        } else {
            if current_length == 0 {
                current_start = index;
            }
            current_length += 1;
        }
    }
    if current_length > best.1 {
        best = (current_start, current_length);
    }

    if best.1 > 0 {
        Some(best)
    } else {
        None
    }
}

/// Static self-check: every wildcard must be exactly inside the patch ranges the
/// signature declares.  A mismatch means the signature table and the patch table drifted
/// apart, so relocated offsets would be wrong — writing must be refused.
pub(crate) fn validate_signatures(set: &PatchSet) -> String {
    for signature in set.signatures {
        if signature.pattern.is_empty() {
            return format!("签名「{}」是空的（占位符没被填上）", signature.name);
        }

        let mut expected = vec![false; signature.pattern.len()];

        for &index in signature.entry_indexes {
            let Some(entry) = set.entries.get(index) else {
                return format!(
                    "签名「{}」引用了不存在的 Patch{}",
                    signature.name,
                    index + 1
                );
            };

            let at = entry.offset as i64 - signature.reference_start as i64;
            if at < 0 || at + entry.len() as i64 > signature.pattern.len() as i64 {
                return format!("签名「{}」装不下 Patch{}", signature.name, index + 1);
            }

            let at = at as usize;
            for slot in expected.iter_mut().skip(at).take(entry.len()) {
                *slot = true;
            }
        }

        for (index, byte) in signature.pattern.iter().enumerate() {
            let wildcard = byte.is_none();
            if wildcard != expected[index] {
                return if wildcard {
                    format!(
                        "签名「{}」第 {index} 字节是通配，但它不属于任何补丁",
                        signature.name
                    )
                } else {
                    format!(
                        "签名「{}」第 {index} 字节是固定值，但它在某处补丁的范围内",
                        signature.name
                    )
                };
            }
        }
    }

    String::new()
}

// ---- writing ----

/// Write the nine sites in place: seek + verify + write, then flush to disk.
/// Only [`super::apply_with_backup`] should call this — alone it has no safety net.
pub(crate) fn write_patches(
    libcef_path: &Path,
    entries: &[PatchEntry],
    offsets: &[u64],
) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(libcef_path)
        .map_err(|error| format!("无法以独占读写打开 libcef.dll：{error}"))?;

    let mut buffer = vec![0u8; 16];
    for (index, entry) in entries.iter().enumerate() {
        let Some(&offset) = offsets.get(index) else {
            return Err(format!("Patch{} 缺少偏移（偏移表不完整）", index + 1));
        };
        let length = entry.len();

        let current = &mut buffer[..length];
        read_at_exact(&mut file, offset, current)
            .map_err(|error| format!("Patch{} (0x{offset:X}) 写前读取失败：{error}", index + 1))?;
        if current != entry.original && current != entry.patched {
            return Err(format!(
                "Patch{} (0x{offset:X}) 写前校验失败：当前字节既非原版也非补丁态：{}",
                index + 1,
                hex_upper(current)
            ));
        }

        file.seek(SeekFrom::Start(offset))
            .map_err(|error| format!("Patch{} (0x{offset:X}) 定位失败：{error}", index + 1))?;
        file.write_all(entry.patched)
            .map_err(|error| format!("Patch{} (0x{offset:X}) 写入失败：{error}", index + 1))?;
    }

    // Explicit flush: without this a crash right after writing looks like success.
    file.sync_all()
        .map_err(|error| format!("写入后同步到磁盘失败：{error}"))?;
    Ok(())
}

/// Best-effort restore from the backup.  The backup is only deleted when the restore
/// succeeded; on failure it stays for manual recovery and the caller must say so.
pub(crate) fn rollback(backup: &Path, target: &Path) -> bool {
    match std::fs::copy(backup, target) {
        Ok(_) => {
            let _ = std::fs::remove_file(backup);
            true
        }
        Err(_) => false,
    }
}

/// Verify that a pre-existing backup still holds the *original* bytes at every site.
///
/// A backup is only useful for rollback if it really is the pre-patch copy.  An existing
/// backup is never overwritten (it may be the only pristine copy left), so before relying
/// on it this check makes mismatches a refusal instead of a silent bad rollback.
pub(crate) fn backup_matches_original(
    backup_path: &Path,
    entries: &[PatchEntry],
    offsets: &[u64],
) -> Result<(), String> {
    let mut file = File::open(backup_path).map_err(|error| format!("读不了备份文件：{error}"))?;
    let mut buffer = vec![0u8; 16];

    for (index, entry) in entries.iter().enumerate() {
        let Some(&offset) = offsets.get(index) else {
            return Err("偏移表不完整".to_string());
        };
        let current = &mut buffer[..entry.len()];
        read_at_exact(&mut file, offset, current)
            .map_err(|error| format!("备份 Patch{} (0x{offset:X}) 读取失败：{error}", index + 1))?;
        if current != entry.original {
            return Err(format!(
                "备份 Patch{} (0x{offset:X}) 不是原版字节：{}",
                index + 1,
                hex_upper(current)
            ));
        }
    }

    Ok(())
}

/// Read the bytes currently sitting at the reference offsets, for diagnostics when the
/// version is rejected (e.g. the 10.x series).  Never fails — a read error is text.
pub(crate) fn actual_bytes_hint(libcef_path: &Path) -> String {
    let Ok(mut file) = File::open(libcef_path) else {
        return format!("读不了 {}", libcef_path.display());
    };

    let mut hints = Vec::with_capacity(ENTRIES.len());
    for (index, entry) in ENTRIES.iter().enumerate() {
        let mut buffer = vec![0u8; entry.len()];
        match read_at_exact(&mut file, entry.offset, &mut buffer) {
            Ok(()) => hints.push(format!(
                "Patch{}(0x{:X})={}",
                index + 1,
                entry.offset,
                hex_upper(&buffer)
            )),
            Err(error) => hints.push(format!(
                "Patch{}(0x{:X})=读取失败（{error}）",
                index + 1,
                entry.offset
            )),
        }
    }
    hints.join("；")
}

// ---- small helpers ----

fn read_at_exact<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    buffer: &mut [u8],
) -> Result<(), String> {
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|error| error.to_string())?;
    reader.read_exact(buffer).map_err(|error| error.to_string())
}

/// Uppercase hex, matching `Convert.ToHexString` in the C# original.
pub(crate) fn hex_upper(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02X}");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_tables_are_self_consistent() {
        assert_eq!(validate_signatures(&real_set()), "");
    }

    #[test]
    fn reference_offsets_match_entries() {
        for (index, entry) in ENTRIES.iter().enumerate() {
            assert_eq!(REFERENCE_OFFSETS[index], entry.offset, "Patch{}", index + 1);
        }
    }

    #[test]
    fn every_entry_wildcard_matches_its_signature() {
        // Additional guard on top of validate_signatures: every declared patch range is
        // fully wildcard, and no fixed byte sits inside one.
        for signature in SIGNATURES.iter() {
            for &index in signature.entry_indexes {
                let entry = ENTRIES[index];
                let at = (entry.offset - signature.reference_start) as usize;
                for offset in at..at + entry.len() {
                    assert!(
                        signature.pattern[offset].is_none(),
                        "签名「{}」第 {offset} 字节应为止通配",
                        signature.name
                    );
                }
            }
        }
    }

    #[test]
    fn backup_path_appends_suffix() {
        let path = Path::new(r"C:\Program Files (x86)\KuGou\20.1.22.27795\libcef.dll");
        let backup = backup_path_for(path);
        assert_eq!(
            backup,
            PathBuf::from(r"C:\Program Files (x86)\KuGou\20.1.22.27795\libcef.dll.npsmediacdp.bak")
        );
        assert_eq!(
            "libcef.dll.npsmediacdp.bak",
            "libcef.dll".to_string() + BACKUP_SUFFIX
        );
    }

    #[test]
    fn hex_upper_is_uppercase() {
        assert_eq!(hex_upper(&[0x0F, 0xA0, 0x00]), "0FA000");
    }

    #[test]
    fn longest_fixed_run_finds_longest_block() {
        let pattern = [Some(1), None, Some(2), Some(3), None, Some(4)];
        assert_eq!(longest_fixed_run(&pattern), Some((2, 2)));
        assert_eq!(longest_fixed_run(&[None, None]), None);
    }
}
