//! QQ 音乐 QRC 逐字歌词解密：hex -> QQ 专用 3DES(DES-EDE3/ECB) -> zlib/deflate -> UTF-8。
//! 算法参考 Lyricify Lyrics Helper 等公开 QRC 解密实现。

use std::io::Read;

const QQ_KEY: &[u8; 24] = b"!@#)(*$%123ZXC!@!@#)(NHL";
const ENCRYPT: u8 = 1;
const DECRYPT: u8 = 0;

const BOX1: [u8; 64] = [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13];
const BOX2: [u8; 64] = [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 15, 12, 0, 1, 10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9];
const BOX3: [u8; 64] = [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12];
const BOX4: [u8; 64] = [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 10, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14];
const BOX5: [u8; 64] = [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3];
const BOX6: [u8; 64] = [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13];
const BOX7: [u8; 64] = [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12];
const BOX8: [u8; 64] = [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11];
const KEY_RND_SHIFT: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const KEY_PERM_C: [usize; 28] = [56, 48, 40, 32, 24, 16, 8, 0, 57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35];
const KEY_PERM_D: [usize; 28] = [62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 60, 52, 44, 36, 28, 20, 12, 4, 27, 19, 11, 3];
const KEY_COMPRESSION: [usize; 48] = [13, 16, 10, 23, 0, 4, 2, 27, 14, 5, 20, 9, 22, 18, 11, 3, 25, 7, 15, 6, 26, 19, 12, 1, 40, 51, 30, 36, 46, 54, 29, 39, 50, 44, 32, 47, 43, 48, 38, 55, 33, 52, 45, 41, 49, 35, 28, 31];

#[inline]
fn gba(a: &[u8], b: usize, c: u32) -> u32 {
    (((a[(b / 32) * 4 + 3 - (b % 32) / 8] as u32) >> (7 - (b % 8))) & 1) << c
}

#[inline]
fn gb_r(a: u32, b: u32, c: u32) -> u32 {
    ((a >> (31 - b)) & 1) << c
}

#[inline]
fn gb_l(a: u32, b: u32, c: u32) -> u32 {
    (a.wrapping_shl(b) & 0x8000_0000) >> c
}

#[inline]
fn fsb(a: u32) -> usize {
    ((a & 0x20) | ((a & 0x1f) >> 1) | ((a & 0x01) << 4)) as usize
}

fn key_schedule(key: &[u8], offset: usize, schedule: &mut [[u8; 6]; 16], mode: u8) {
    let (mut c, mut d) = (0u32, 0u32);
    for i in 0..28 {
        c |= gba(key, KEY_PERM_C[i] + offset * 8, 31 - i as u32);
        d |= gba(key, KEY_PERM_D[i] + offset * 8, 31 - i as u32);
    }
    for i in 0..16 {
        let shift = KEY_RND_SHIFT[i];
        c = ((c << shift) | (c >> (28 - shift))) & 0xFFFF_FFF0;
        d = ((d << shift) | (d >> (28 - shift))) & 0xFFFF_FFF0;
        let to_gen = if mode == DECRYPT { 15 - i } else { i };
        for k in 0..6 {
            schedule[to_gen][k] = 0;
        }
        for k in 0..24 {
            let bit = gb_r(c, KEY_COMPRESSION[k] as u32, 7 - (k % 8) as u32);
            schedule[to_gen][k / 8] |= bit as u8;
        }
        for k in 24..48 {
            let bit = gb_r(d, (KEY_COMPRESSION[k] - 27) as u32, 7 - (k % 8) as u32);
            schedule[to_gen][k / 8] |= bit as u8;
        }
    }
}

fn triple_des_key_setup(key: &[u8], schedule: &mut [[[u8; 6]; 16]; 3], mode: u8) {
    if mode == ENCRYPT {
        key_schedule(key, 0, &mut schedule[0], ENCRYPT);
        key_schedule(key, 8, &mut schedule[1], DECRYPT);
        key_schedule(key, 16, &mut schedule[2], ENCRYPT);
    } else {
        key_schedule(key, 0, &mut schedule[2], DECRYPT);
        key_schedule(key, 8, &mut schedule[1], ENCRYPT);
        key_schedule(key, 16, &mut schedule[0], DECRYPT);
    }
}

fn initial_permutation(state: &mut [u32; 2], input: &[u8; 8]) {
    state[0] = gba(input, 57, 31) | gba(input, 49, 30) | gba(input, 41, 29) | gba(input, 33, 28)
        | gba(input, 25, 27) | gba(input, 17, 26) | gba(input, 9, 25) | gba(input, 1, 24)
        | gba(input, 59, 23) | gba(input, 51, 22) | gba(input, 43, 21) | gba(input, 35, 20)
        | gba(input, 27, 19) | gba(input, 19, 18) | gba(input, 11, 17) | gba(input, 3, 16)
        | gba(input, 61, 15) | gba(input, 53, 14) | gba(input, 45, 13) | gba(input, 37, 12)
        | gba(input, 29, 11) | gba(input, 21, 10) | gba(input, 13, 9) | gba(input, 5, 8)
        | gba(input, 63, 7) | gba(input, 55, 6) | gba(input, 47, 5) | gba(input, 39, 4)
        | gba(input, 31, 3) | gba(input, 23, 2) | gba(input, 15, 1) | gba(input, 7, 0);
    state[1] = gba(input, 56, 31) | gba(input, 48, 30) | gba(input, 40, 29) | gba(input, 32, 28)
        | gba(input, 24, 27) | gba(input, 16, 26) | gba(input, 8, 25) | gba(input, 0, 24)
        | gba(input, 58, 23) | gba(input, 50, 22) | gba(input, 42, 21) | gba(input, 34, 20)
        | gba(input, 26, 19) | gba(input, 18, 18) | gba(input, 10, 17) | gba(input, 2, 16)
        | gba(input, 60, 15) | gba(input, 52, 14) | gba(input, 44, 13) | gba(input, 36, 12)
        | gba(input, 28, 11) | gba(input, 20, 10) | gba(input, 12, 9) | gba(input, 4, 8)
        | gba(input, 62, 7) | gba(input, 54, 6) | gba(input, 46, 5) | gba(input, 38, 4)
        | gba(input, 30, 3) | gba(input, 22, 2) | gba(input, 14, 1) | gba(input, 6, 0);
}

fn inverse_initial_permutation(state: &[u32; 2], output: &mut [u8; 8]) {
    const OI: [usize; 8] = [3, 2, 1, 0, 7, 6, 5, 4];
    const BO: [u32; 8] = [7, 6, 5, 4, 3, 2, 1, 0];
    for i in 0..8 {
        output[OI[i]] = (gb_r(state[1], BO[i], 7)
            | gb_r(state[0], BO[i], 6)
            | gb_r(state[1], BO[i] + 8, 5)
            | gb_r(state[0], BO[i] + 8, 4)
            | gb_r(state[1], BO[i] + 16, 3)
            | gb_r(state[0], BO[i] + 16, 2)
            | gb_r(state[1], BO[i] + 24, 1)
            | gb_r(state[0], BO[i] + 24, 0)) as u8;
    }
}

fn f(state_in: u32, key: &[u8; 6]) -> u32 {
    let t1 = gb_l(state_in, 31, 0)
        | ((state_in & 0xF000_0000) >> 1)
        | gb_l(state_in, 4, 5)
        | gb_l(state_in, 3, 6)
        | ((state_in & 0x0F00_0000) >> 3)
        | gb_l(state_in, 8, 11)
        | gb_l(state_in, 7, 12)
        | ((state_in & 0x00F0_0000) >> 5)
        | gb_l(state_in, 12, 17)
        | gb_l(state_in, 11, 18)
        | ((state_in & 0x000F_0000) >> 7)
        | gb_l(state_in, 16, 23);
    let t2 = gb_l(state_in, 15, 0)
        | (state_in & 0x0000_F000).wrapping_shl(15)
        | gb_l(state_in, 20, 5)
        | gb_l(state_in, 19, 6)
        | (state_in & 0x0000_0F00).wrapping_shl(13)
        | gb_l(state_in, 24, 11)
        | gb_l(state_in, 23, 12)
        | (state_in & 0x0000_00F0).wrapping_shl(11)
        | gb_l(state_in, 28, 17)
        | gb_l(state_in, 27, 18)
        | (state_in & 0x0000_000F).wrapping_shl(9)
        | gb_l(state_in, 0, 23);
    let x0 = ((t1 >> 24) & 0xFF) ^ key[0] as u32;
    let x1 = ((t1 >> 16) & 0xFF) ^ key[1] as u32;
    let x2 = ((t1 >> 8) & 0xFF) ^ key[2] as u32;
    let x3 = ((t2 >> 24) & 0xFF) ^ key[3] as u32;
    let x4 = ((t2 >> 16) & 0xFF) ^ key[4] as u32;
    let x5 = ((t2 >> 8) & 0xFF) ^ key[5] as u32;
    let s = ((BOX1[fsb(x0 >> 2)] as u32) << 28)
        | ((BOX2[fsb(((x0 & 3) << 4) | (x1 >> 4))] as u32) << 24)
        | ((BOX3[fsb(((x1 & 0x0F) << 2) | (x2 >> 6))] as u32) << 20)
        | ((BOX4[fsb(x2 & 0x3F)] as u32) << 16)
        | ((BOX5[fsb(x3 >> 2)] as u32) << 12)
        | ((BOX6[fsb(((x3 & 3) << 4) | (x4 >> 4))] as u32) << 8)
        | ((BOX7[fsb(((x4 & 0x0F) << 2) | (x5 >> 6))] as u32) << 4)
        | (BOX8[fsb(x5 & 0x3F)] as u32);
    gb_l(s, 15, 0)
        | gb_l(s, 6, 1)
        | gb_l(s, 19, 2)
        | gb_l(s, 20, 3)
        | gb_l(s, 28, 4)
        | gb_l(s, 11, 5)
        | gb_l(s, 27, 6)
        | gb_l(s, 16, 7)
        | gb_l(s, 0, 8)
        | gb_l(s, 14, 9)
        | gb_l(s, 22, 10)
        | gb_l(s, 25, 11)
        | gb_l(s, 4, 12)
        | gb_l(s, 17, 13)
        | gb_l(s, 30, 14)
        | gb_l(s, 9, 15)
        | gb_l(s, 1, 16)
        | gb_l(s, 7, 17)
        | gb_l(s, 23, 18)
        | gb_l(s, 13, 19)
        | gb_l(s, 31, 20)
        | gb_l(s, 26, 21)
        | gb_l(s, 2, 22)
        | gb_l(s, 8, 23)
        | gb_l(s, 18, 24)
        | gb_l(s, 12, 25)
        | gb_l(s, 29, 26)
        | gb_l(s, 5, 27)
        | gb_l(s, 21, 28)
        | gb_l(s, 10, 29)
        | gb_l(s, 3, 30)
        | gb_l(s, 24, 31)
}

fn crypt(input: &[u8; 8], output: &mut [u8; 8], key: &[[u8; 6]; 16]) {
    let mut state = [0u32; 2];
    initial_permutation(&mut state, input);
    for i in 0..15 {
        let t = state[1];
        state[1] = f(state[1], &key[i]) ^ state[0];
        state[0] = t;
    }
    state[0] = f(state[1], &key[15]) ^ state[0];
    inverse_initial_permutation(&state, output);
}

fn triple_des_crypt(input: &[u8; 8], output: &mut [u8; 8], schedule: &[[[u8; 6]; 16]; 3]) {
    let mut mid = [0u8; 8];
    crypt(input, &mut mid, &schedule[0]);
    crypt(&mid, output, &schedule[1]);
    let mid2 = *output;
    crypt(&mid2, output, &schedule[2]);
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn hex_val(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

/// hex -> QQ 专用 3DES 解密 -> zlib/deflate 解压 -> UTF-8 文本；非 hex 明文原样返回
pub fn decrypt_qrc_text(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if !is_hex(s) {
        return Some(s.to_string());
    }
    let bytes = s.as_bytes();
    let mut enc = Vec::with_capacity(bytes.len() / 2);
    for i in (0..bytes.len()).step_by(2) {
        enc.push((hex_val(bytes[i]) << 4) | hex_val(bytes[i + 1]));
    }
    let mut schedule = [[[0u8; 6]; 16]; 3];
    triple_des_key_setup(QQ_KEY, &mut schedule, DECRYPT);
    let mut out = vec![0u8; enc.len()];
    let (mut block_in, mut block_out) = ([0u8; 8], [0u8; 8]);
    for (idx, chunk) in enc.chunks(8).enumerate() {
        block_in = [0u8; 8];
        let n = chunk.len();
        block_in[..n].copy_from_slice(chunk);
        triple_des_crypt(&block_in, &mut block_out, &schedule);
        let base = idx * 8;
        out[base..base + n].copy_from_slice(&block_out[..n]);
    }
    let mut text = String::new();
    if flate2::read::ZlibDecoder::new(&out[..])
        .read_to_string(&mut text)
        .is_err()
    {
        text.clear();
        if flate2::read::DeflateDecoder::new(&out[..])
            .read_to_string(&mut text)
            .is_err()
        {
            return None;
        }
    }
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}
