//! QQ 音乐 QRC 逐字歌词解密：hex -> QQ 专用 3DES(DES-EDE3/ECB) -> zlib/deflate -> UTF-8。
//! 算法参考 Lyricify Lyrics Helper 等公开 QRC 解密实现。

use miniz_oxide::inflate::{decompress_to_vec_with_limit, decompress_to_vec_zlib_with_limit};

const QQ_KEY: &[u8; 24] = b"!@#)(*$%123ZXC!@!@#)(NHL";
/// 防止异常压缩流触发内存膨胀（单首 QRC 通常 2~30KB）
const MAX_QRC_BYTES: usize = 512 * 1024;

const SBOX: [[u8; 64]; 8] = [
    [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
    [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 15, 12, 0, 1, 10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
    [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
    [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 10, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
    [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
    [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
    [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
    [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
];
const PBOX: [u8; 32] = [15, 6, 19, 20, 28, 11, 27, 16, 0, 14, 22, 25, 4, 17, 30, 9, 1, 7, 23, 13, 31, 26, 2, 8, 18, 12, 29, 5, 21, 10, 3, 24];
const KEY_SHIFTS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const PC1_C: [usize; 28] = [56, 48, 40, 32, 24, 16, 8, 0, 57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35];
const PC1_D: [usize; 28] = [62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 60, 52, 44, 36, 28, 20, 12, 4, 27, 19, 11, 3];
const PC2: [usize; 48] = [13, 16, 10, 23, 0, 4, 2, 27, 14, 5, 20, 9, 22, 18, 11, 3, 25, 7, 15, 6, 26, 19, 12, 1, 40, 51, 30, 36, 46, 54, 29, 39, 50, 44, 32, 47, 43, 48, 38, 55, 33, 52, 45, 41, 49, 35, 28, 31];

#[inline]
fn gba(a: &[u8], b: usize, c: u32) -> u32 {
    (((a[(b / 32) * 4 + 3 - (b % 32) / 8] as u32) >> (7 - (b % 8))) & 1) << c
}

#[inline]
fn gb_r(a: u32, b: u32, c: u32) -> u32 {
    ((a >> (31 - b)) & 1) << c
}

fn key_schedule(offset: usize, decrypt: bool) -> [u64; 16] {
    let (mut c, mut d) = (0u32, 0u32);
    for i in 0..28 {
        c |= gba(QQ_KEY, PC1_C[i] + offset * 8, 31 - i as u32);
        d |= gba(QQ_KEY, PC1_D[i] + offset * 8, 31 - i as u32);
    }
    let mut sched = [0u64; 16];
    for i in 0..16 {
        let s = KEY_SHIFTS[i];
        c = ((c << s) | (c >> (28 - s))) & 0xFFFF_FFF0;
        d = ((d << s) | (d >> (28 - s))) & 0xFFFF_FFF0;
        // 后 24 位保留 QQ 魔改偏移 -27，与官方 QRC 密文一致
        let mut k48 = 0u64;
        for k in 0..24 {
            k48 |= (gb_r(c, PC2[k] as u32, 0) as u64) << (47 - k);
            k48 |= (gb_r(d, (PC2[k + 24] - 27) as u32, 0) as u64) << (23 - k);
        }
        sched[if decrypt { 15 - i } else { i }] = k48;
    }
    sched
}

fn feistel(r: u32, key: u64) -> u32 {
    let mut s_out = 0u32;
    for s in 0..8 {
        let x = (r.rotate_left((s * 4 + 5) as u32) & 0x3F) ^ ((key >> (42 - s * 6)) & 0x3F) as u32;
        let idx = ((x & 0x20) | ((x & 0x1F) >> 1) | ((x & 1) << 4)) as usize;
        s_out |= (SBOX[s][idx] as u32) << (28 - s * 4);
    }
    PBOX.iter().enumerate().fold(0u32, |acc, (i, &p)| acc | gb_r(s_out, p as u32, 31 - i as u32))
}

fn triple_des_in_place(buf: &mut [u8], sched: &[[u64; 16]; 3]) {
    for chunk in buf.chunks_exact_mut(8) {
        let blk: &mut [u8; 8] = chunk.try_into().unwrap();
        for keys in sched {
            let (mut l, mut r) = (0u32, 0u32);
            for i in 0..32 {
                let base = (7 - i % 8) * 8 + (i / 8) * 2;
                l |= gba(blk, base + 1, 31 - i as u32);
                r |= gba(blk, base, 31 - i as u32);
            }
            for &k in &keys[..15] {
                let next_r = feistel(r, k) ^ l;
                l = r;
                r = next_r;
            }
            l ^= feistel(r, keys[15]);
            for i in 0..8 {
                let bo = 7 - i as u32;
                blk[i ^ 3] = (0..4).fold(0u32, |acc, j| {
                    acc | gb_r(r, bo + j * 8, 7 - j * 2) | gb_r(l, bo + j * 8, 6 - j * 2)
                }) as u8;
            }
        }
    }
}

/// hex -> QQ 专用 3DES 就地解密 -> 有界 zlib/deflate 解压 -> UTF-8；非 hex 明文原样返回
pub fn decrypt_qrc_text(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.len() % 2 != 0 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Some(s.to_string());
    }
    if bytes.len() % 16 != 0 {
        return None; // 3DES-ECB 密文须为 8 字节（16 个 hex 字符）倍数
    }
    let nibble = |b: u8| (b & 0x0F) + (b >> 6) * 9;
    let mut buf: Vec<u8> = bytes.chunks_exact(2).map(|p| (nibble(p[0]) << 4) | nibble(p[1])).collect();
    triple_des_in_place(&mut buf, &[key_schedule(16, true), key_schedule(8, false), key_schedule(0, true)]);
    let plain = decompress_to_vec_zlib_with_limit(&buf, MAX_QRC_BYTES)
        .or_else(|_| decompress_to_vec_with_limit(&buf, MAX_QRC_BYTES))
        .ok()?;
    let text = String::from_utf8(plain).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encrypt_for_test(plain: &[u8]) -> String {
        let mut buf = miniz_oxide::deflate::compress_to_vec_zlib(plain, 6);
        buf.resize((buf.len() + 7) & !7, 0);
        triple_des_in_place(&mut buf, &[key_schedule(0, false), key_schedule(8, true), key_schedule(16, false)]);
        buf.iter().map(|b| format!("{b:02X}")).collect()
    }

    #[test]
    fn decrypt_qrc_roundtrip_guards_alignment_and_zip_bomb() {
        // 黄金密文向量（对应原版 QQ 3DES + zlib 加密 "[0,1000]A(0,500)B(500,500)"）
        assert_eq!(
            decrypt_qrc_text("BB1DB48DC814CA52483F25823FFDCEC810F117C9E5EF946C242154DD0B30C7BE").as_deref(),
            Some("[0,1000]A(0,500)B(500,500)")
        );
        let sample = "<Lyric_1 LyricContent=\"[0,1000]故事(0,500)的小黄花(500,500)\"/>";
        assert_eq!(decrypt_qrc_text(&encrypt_for_test(sample.as_bytes())).as_deref(), Some(sample));
        assert_eq!(decrypt_qrc_text("[00:01.00]plain").as_deref(), Some("[00:01.00]plain"));
        assert!(decrypt_qrc_text("   ").is_none());
        assert!(decrypt_qrc_text("AABBCC").is_none());
        assert!(decrypt_qrc_text(&encrypt_for_test(&vec![b'a'; MAX_QRC_BYTES + 1024])).is_none());
    }
}
