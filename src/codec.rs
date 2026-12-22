//! Pure-Rust codecs for ViceLAN Story Co-op cutscene streaming.
//!
//! * Audio: stateless IMA-ADPCM (`VA1`) — ~4:1 compression, ~1 µs/packet.
//! * Video: integer 8×8 YCbCr 4:2:0 DCT + JPEG-style quantization + delta
//!   block-skip (`VLV1`) with periodic intra refresh — zero external crates.

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u8 = 2;

const AUDIO_MAGIC: &[u8; 3] = b"VA1";
const VIDEO_MAGIC: &[u8; 4] = b"VLV1";
const MAX_VIDEO_WIDTH: u32 = 1920;
const MAX_VIDEO_HEIGHT: u32 = 1080;
const MAX_AUDIO_CHANNELS: usize = 2;
const MAX_AUDIO_FRAMES: usize = 4096;

// ---- IMA-ADPCM Audio -------------------------------------------------------

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

#[inline]
fn ima_encode_sample(sample: i16, predictor: &mut i32, index: &mut i32) -> u8 {
    let step = STEP_TABLE[*index as usize];
    let mut diff = i32::from(sample) - *predictor;
    let mut code = 0u8;
    if diff < 0 {
        code = 8;
        diff = -diff;
    }
    let mut vpdiff = step >> 3;
    if diff >= step {
        code |= 4;
        diff -= step;
        vpdiff += step;
    }
    let step2 = step >> 1;
    if diff >= step2 {
        code |= 2;
        diff -= step2;
        vpdiff += step2;
    }
    let step4 = step >> 2;
    if diff >= step4 {
        code |= 1;
        vpdiff += step4;
    }
    if code & 8 != 0 {
        *predictor -= vpdiff;
    } else {
        *predictor += vpdiff;
    }
    *predictor = (*predictor).clamp(-32768, 32767);
    *index = (*index + INDEX_TABLE[code as usize]).clamp(0, 88);
    code
}

#[inline]
fn ima_decode_nibble(code: u8, predictor: &mut i32, index: &mut i32) -> i16 {
    let step = STEP_TABLE[*index as usize];
    let mut vpdiff = step >> 3;
    if code & 4 != 0 {
        vpdiff += step;
    }
    if code & 2 != 0 {
        vpdiff += step >> 1;
    }
    if code & 1 != 0 {
        vpdiff += step >> 2;
    }
    if code & 8 != 0 {
        *predictor -= vpdiff;
    } else {
        *predictor += vpdiff;
    }
    *predictor = (*predictor).clamp(-32768, 32767);
    *index = (*index + INDEX_TABLE[(code & 0x0F) as usize]).clamp(0, 88);
    *predictor as i16
}

/// Encodes interleaved 16-bit PCM into a self-contained `VA1` IMA-ADPCM packet.
pub fn encode_adpcm(pcm: &[i16], channels: u8, sample_rate: u32) -> Vec<u8> {
    let ch = usize::from(channels).clamp(1, MAX_AUDIO_CHANNELS);
    let frames = (pcm.len() / ch).min(u16::MAX as usize);
    let rem_samples = frames.saturating_sub(1) * ch;
    let nibble_bytes = rem_samples.div_ceil(2);
    let mut out = Vec::with_capacity(11 + ch * 4 + nibble_bytes);
    out.extend_from_slice(AUDIO_MAGIC);
    out.push(ch as u8);
    out.push(0); // reserved
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(frames as u16).to_le_bytes());

    if frames == 0 {
        for _ in 0..ch {
            out.extend_from_slice(&0i16.to_le_bytes());
            out.push(0);
            out.push(0);
        }
        return out;
    }

    let mut pred = [0i32; MAX_AUDIO_CHANNELS];
    let mut idx = [0i32; MAX_AUDIO_CHANNELS];
    for c in 0..ch {
        pred[c] = i32::from(pcm[c]);
        out.extend_from_slice(&pcm[c].to_le_bytes());
        out.push(0);
        out.push(0);
    }

    let mut byte = 0u8;
    let mut low = true;
    for f in 1..frames {
        for c in 0..ch {
            let code = ima_encode_sample(pcm[f * ch + c], &mut pred[c], &mut idx[c]);
            if low {
                byte = code & 0x0F;
                low = false;
            } else {
                byte |= (code & 0x0F) << 4;
                out.push(byte);
                low = true;
            }
        }
    }
    if !low {
        out.push(byte);
    }
    out
}

/// Decodes a `VA1` IMA-ADPCM packet back to `(sample_rate, channels, pcm)`.
pub fn decode_adpcm(data: &[u8]) -> Result<(u32, u8, Vec<i16>), String> {
    if data.len() < 11 {
        return Err("audio packet too short".into());
    }
    if &data[0..3] != AUDIO_MAGIC {
        return Err("bad audio magic".into());
    }
    let ch = usize::from(data[3]);
    if ch == 0 || ch > MAX_AUDIO_CHANNELS {
        return Err(format!("unsupported audio channel count: {ch}"));
    }
    let sample_rate = u32::from_le_bytes([data[5], data[6], data[7], data[8]]);
    let frames = usize::from(u16::from_le_bytes([data[9], data[10]]));
    if !(8_000..=192_000).contains(&sample_rate) || frames > MAX_AUDIO_FRAMES {
        return Err("invalid audio header".into());
    }
    let state_end = 11 + ch * 4;
    if data.len() < state_end {
        return Err("truncated audio predictor state".into());
    }
    let rem_samples = frames.saturating_sub(1) * ch;
    let need_bytes = rem_samples.div_ceil(2);
    if data.len() < state_end + need_bytes {
        return Err("truncated audio payload".into());
    }

    let mut pred = [0i32; MAX_AUDIO_CHANNELS];
    let mut idx = [0i32; MAX_AUDIO_CHANNELS];
    for c in 0..ch {
        let base = 11 + c * 4;
        pred[c] = i32::from(i16::from_le_bytes([data[base], data[base + 1]]));
        idx[c] = i32::from(data[base + 2].min(88));
    }

    let mut pcm = Vec::with_capacity(frames * ch);
    if frames == 0 {
        return Ok((sample_rate, ch as u8, pcm));
    }
    for c in 0..ch {
        pcm.push(pred[c] as i16);
    }

    let nibbles = &data[state_end..];
    let mut sample_idx = 0usize;
    for f in 1..frames {
        let _ = f;
        for c in 0..ch {
            let b = nibbles[sample_idx / 2];
            let code = if sample_idx.is_multiple_of(2) { b & 0x0F } else { (b >> 4) & 0x0F };
            sample_idx += 1;
            pcm.push(ima_decode_nibble(code, &mut pred[c], &mut idx[c]));
        }
    }
    Ok((sample_rate, ch as u8, pcm))
}

// ---- 8x8 Integer DCT + Quantization + Delta Block-Skip Video ---------------

/// Standard JPEG luma quantization table.
const Q_LUMA: [i32; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61,
    12, 12, 14, 19, 26, 58, 60, 55,
    14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62,
    18, 22, 37, 56, 68, 109, 103, 77,
    24, 35, 55, 64, 81, 104, 113, 92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103, 99,
];

/// Standard JPEG chroma quantization table.
const Q_CHROMA: [i32; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99,
    18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

/// Standard JPEG zigzag scan order (index -> row-major offset).
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10,
    17, 24, 32, 25, 18, 11, 4, 5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

/// Orthonormal 8x8 DCT-II basis matrix scaled by 4096 (`round(alpha(u) * cos(...) * 4096)`).
const DCT_COS: [[i32; 8]; 8] = [
    [1448, 1448, 1448, 1448, 1448, 1448, 1448, 1448],
    [2009, 1703, 1138, 400, -400, -1138, -1703, -2009],
    [1892, 784, -784, -1892, -1892, -784, 784, 1892],
    [1703, -400, -2009, -1138, 1138, 2009, 400, -1703],
    [1448, -1448, -1448, 1448, 1448, -1448, -1448, 1448],
    [1138, -2009, 400, 1703, -1703, -400, 2009, -1138],
    [784, -1892, 1892, -784, -784, 1892, -1892, 784],
    [400, -1138, 1703, -2009, 2009, -1703, 1138, -400],
];

fn build_quant_table(base: &[i32; 64], quality: u8) -> [i32; 64] {
    let q = i32::from(quality.clamp(10, 95));
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    let mut out = [1i32; 64];
    for i in 0..64 {
        let v = (base[i] * scale + 50) / 100;
        out[i] = v.clamp(1, 255);
    }
    out
}

#[inline]
fn fdct_8x8(input: &[i32; 64], out: &mut [i32; 64]) {
    let mut tmp = [0i32; 64];
    for r in 0..8 {
        let row = &input[r * 8..r * 8 + 8];
        for u in 0..8 {
            let c = &DCT_COS[u];
            let sum = row[0] * c[0]
                + row[1] * c[1]
                + row[2] * c[2]
                + row[3] * c[3]
                + row[4] * c[4]
                + row[5] * c[5]
                + row[6] * c[6]
                + row[7] * c[7];
            tmp[r * 8 + u] = (sum + 2048) >> 12;
        }
    }
    for u in 0..8 {
        for v in 0..8 {
            let c = &DCT_COS[v];
            let sum = tmp[u] * c[0]
                + tmp[8 + u] * c[1]
                + tmp[16 + u] * c[2]
                + tmp[24 + u] * c[3]
                + tmp[32 + u] * c[4]
                + tmp[40 + u] * c[5]
                + tmp[48 + u] * c[6]
                + tmp[56 + u] * c[7];
            out[v * 8 + u] = (sum + 2048) >> 12;
        }
    }
}

#[inline]
fn idct_8x8(coeffs: &[i32; 64], out: &mut [i32; 64]) {
    let mut tmp = [0i32; 64];
    for u in 0..8 {
        for r in 0..8 {
            let sum = coeffs[u] * DCT_COS[0][r]
                + coeffs[8 + u] * DCT_COS[1][r]
                + coeffs[16 + u] * DCT_COS[2][r]
                + coeffs[24 + u] * DCT_COS[3][r]
                + coeffs[32 + u] * DCT_COS[4][r]
                + coeffs[40 + u] * DCT_COS[5][r]
                + coeffs[48 + u] * DCT_COS[6][r]
                + coeffs[56 + u] * DCT_COS[7][r];
            tmp[r * 8 + u] = (sum + 2048) >> 12;
        }
    }
    for r in 0..8 {
        let row = &tmp[r * 8..r * 8 + 8];
        for c in 0..8 {
            let sum = row[0] * DCT_COS[0][c]
                + row[1] * DCT_COS[1][c]
                + row[2] * DCT_COS[2][c]
                + row[3] * DCT_COS[3][c]
                + row[4] * DCT_COS[4][c]
                + row[5] * DCT_COS[5][c]
                + row[6] * DCT_COS[6][c]
                + row[7] * DCT_COS[7][c];
            out[r * 8 + c] = (sum + 2048) >> 12;
        }
    }
}

#[inline]
fn write_svarint(out: &mut Vec<u8>, value: i32) {
    let mut zz = ((value << 1) ^ (value >> 31)) as u32;
    loop {
        let mut byte = (zz & 0x7F) as u8;
        zz >>= 7;
        if zz != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if zz == 0 {
            break;
        }
    }
}

#[inline]
fn read_svarint(data: &[u8], pos: &mut usize) -> Result<i32, String> {
    let mut zz = 0u32;
    let mut shift = 0u32;
    loop {
        if *pos >= data.len() || shift > 28 {
            return Err("truncated or invalid varint".into());
        }
        let byte = data[*pos];
        *pos += 1;
        zz |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    Ok(((zz >> 1) as i32) ^ -((zz & 1) as i32))
}

#[inline]
fn encode_block(plane: &[u8], stride: usize, bx: usize, by: usize, quant: &[i32; 64], out: &mut Vec<u8>) {
    let mut block = [0i32; 64];
    for r in 0..8 {
        let row = &plane[(by + r) * stride + bx..][..8];
        for c in 0..8 {
            block[r * 8 + c] = i32::from(row[c]) - 128;
        }
    }
    let mut dct = [0i32; 64];
    fdct_8x8(&block, &mut dct);

    let mut zz = [0i32; 64];
    for i in 0..64 {
        let idx = ZIGZAG[i];
        let q = quant[idx];
        let c = dct[idx];
        zz[i] = if c >= 0 { (c + q / 2) / q } else { (c - q / 2) / q };
    }

    write_svarint(out, zz[0]);

    let mut run = 0usize;
    let mut i = 1usize;
    while i < 64 {
        let v = zz[i];
        if v == 0 {
            run += 1;
            i += 1;
            continue;
        }
        while run >= 15 {
            out.push(0xF0);
            run -= 15;
        }
        if (-7..=-1).contains(&v) {
            let code = (v + 8) as u8; // -7..=-1 -> 1..=7
            out.push(((run as u8) << 4) | code);
        } else if (1..=7).contains(&v) {
            let code = (v + 7) as u8; // 1..=7 -> 8..=14
            out.push(((run as u8) << 4) | code);
        } else {
            out.push(((run as u8) << 4) | 15);
            write_svarint(out, v);
        }
        run = 0;
        i += 1;
    }
    if run > 0 {
        out.push(0x00); // EOB
    }
}

#[inline]
fn decode_block(
    data: &[u8],
    pos: &mut usize,
    quant: &[i32; 64],
    plane: &mut [u8],
    stride: usize,
    bx: usize,
    by: usize,
) -> Result<(), String> {
    let mut dct = [0i32; 64];
    let dc = read_svarint(data, pos)?;
    dct[0] = dc.saturating_mul(quant[0]);

    let mut i = 1usize;
    while i < 64 {
        if *pos >= data.len() {
            return Err("truncated video block".into());
        }
        let ctrl = data[*pos];
        *pos += 1;
        if ctrl == 0x00 {
            break; // EOB
        }
        if ctrl == 0xF0 {
            i += 15;
            if i > 64 {
                return Err("video zero-run overflow".into());
            }
            continue;
        }
        let run = usize::from(ctrl >> 4);
        let mag = ctrl & 0x0F;
        i += run;
        if i >= 64 {
            return Err("video coefficient index overflow".into());
        }
        let qv = match mag {
            1..=7 => i32::from(mag) - 8,
            8..=14 => i32::from(mag) - 7,
            15 => read_svarint(data, pos)?,
            _ => return Err("invalid video coefficient code".into()),
        };
        let idx = ZIGZAG[i];
        dct[idx] = qv.saturating_mul(quant[idx]);
        i += 1;
    }

    let mut spatial = [0i32; 64];
    idct_8x8(&dct, &mut spatial);
    for r in 0..8 {
        let row = &mut plane[(by + r) * stride + bx..][..8];
        for c in 0..8 {
            row[c] = (spatial[r * 8 + c] + 128).clamp(0, 255) as u8;
        }
    }
    Ok(())
}

fn block_sad(curr: &[u8], prev: &[u8], stride: usize, bx: usize, by: usize) -> u32 {
    let mut sad = 0u32;
    for r in 0..8 {
        let off = (by + r) * stride + bx;
        let cr = &curr[off..off + 8];
        let pr = &prev[off..off + 8];
        for c in 0..8 {
            sad += cr[c].abs_diff(pr[c]) as u32;
        }
    }
    sad
}

/// Converts BGRA (`0xAARRGGBB` `u32` pixels) into padded 4:2:0 Y, Cb, Cr planes.
#[allow(clippy::too_many_arguments)]
fn bgra_to_yuv420(bgra: &[u32], w: usize, h: usize, pw: usize, ph: usize, y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
    let cw = pw / 2;
    for row in 0..ph {
        let sy = row.min(h - 1);
        let src_row = &bgra[sy * w..sy * w + w];
        let y_row = &mut y[row * pw..row * pw + pw];
        for col in 0..pw {
            let sx = col.min(w - 1);
            let px = src_row[sx];
            let b = (px & 0xFF) as i32;
            let g = ((px >> 8) & 0xFF) as i32;
            let r = ((px >> 16) & 0xFF) as i32;
            let yy = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            y_row[col] = yy.clamp(0, 255) as u8;
        }
    }
    let ch = ph / 2;
    for crow in 0..ch {
        let sy0 = (crow * 2).min(h - 1);
        let sy1 = (crow * 2 + 1).min(h - 1);
        for ccol in 0..cw {
            let sx0 = (ccol * 2).min(w - 1);
            let sx1 = (ccol * 2 + 1).min(w - 1);
            let mut rsum = 0i32;
            let mut gsum = 0i32;
            let mut bsum = 0i32;
            for (sy, sx) in [(sy0, sx0), (sy0, sx1), (sy1, sx0), (sy1, sx1)] {
                let px = bgra[sy * w + sx];
                bsum += (px & 0xFF) as i32;
                gsum += ((px >> 8) & 0xFF) as i32;
                rsum += ((px >> 16) & 0xFF) as i32;
            }
            let r = rsum >> 2;
            let g = gsum >> 2;
            let b = bsum >> 2;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            let idx = crow * cw + ccol;
            cb[idx] = u.clamp(0, 255) as u8;
            cr[idx] = v.clamp(0, 255) as u8;
        }
    }
}

/// Converts padded 4:2:0 Y, Cb, Cr planes back to opaque BGRA (`0xFFRRGGBB`).
fn yuv420_to_bgra(y: &[u8], cb: &[u8], cr: &[u8], w: usize, h: usize, pw: usize, out: &mut [u32]) {
    let cw = pw / 2;
    for row in 0..h {
        let y_row = &y[row * pw..];
        let c_row = (row / 2) * cw;
        let dst = &mut out[row * w..row * w + w];
        for col in 0..w {
            let yy = i32::from(y_row[col]) - 16;
            let cc = c_row + col / 2;
            let u = i32::from(cb[cc]) - 128;
            let v = i32::from(cr[cc]) - 128;
            let c = 298 * yy.max(0);
            let r = ((c + 409 * v + 128) >> 8).clamp(0, 255) as u32;
            let g = ((c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u32;
            let b = ((c + 516 * u + 128) >> 8).clamp(0, 255) as u32;
            dst[col] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_plane(
    curr: &[u8],
    prev: &[u8],
    pw: usize,
    ph: usize,
    quant: &[i32; 64],
    keyframe: bool,
    threshold: u32,
    frame_idx: u32,
    out: &mut Vec<u8>,
) {
    let bx_count = pw / 8;
    let by_count = ph / 8;
    let total = bx_count * by_count;
    if keyframe {
        for by in 0..by_count {
            for bx in 0..bx_count {
                encode_block(curr, pw, bx * 8, by * 8, quant, out);
            }
        }
        return;
    }

    let mask_bytes = total.div_ceil(8);
    let mask_start = out.len();
    out.resize(mask_start + mask_bytes, 0);
    let phase = (frame_idx as usize) % 24;
    for by in 0..by_count {
        for bx in 0..bx_count {
            let idx = by * bx_count + bx;
            let changed = idx % 24 == phase || block_sad(curr, prev, pw, bx * 8, by * 8) >= threshold;
            if changed {
                out[mask_start + idx / 8] |= 1 << (idx % 8);
                encode_block(curr, pw, bx * 8, by * 8, quant, out);
            }
        }
    }
}

fn decode_plane(
    data: &[u8],
    pos: &mut usize,
    pw: usize,
    ph: usize,
    quant: &[i32; 64],
    keyframe: bool,
    plane: &mut [u8],
) -> Result<(), String> {
    let bx_count = pw / 8;
    let by_count = ph / 8;
    let total = bx_count * by_count;
    if keyframe {
        for by in 0..by_count {
            for bx in 0..bx_count {
                decode_block(data, pos, quant, plane, pw, bx * 8, by * 8)?;
            }
        }
        return Ok(());
    }

    let mask_bytes = total.div_ceil(8);
    if *pos + mask_bytes > data.len() {
        return Err("truncated video delta mask".into());
    }
    let mask_start = *pos;
    *pos += mask_bytes;
    for by in 0..by_count {
        for bx in 0..bx_count {
            let idx = by * bx_count + bx;
            if data[mask_start + idx / 8] & (1 << (idx % 8)) != 0 {
                decode_block(data, pos, quant, plane, pw, bx * 8, by * 8)?;
            }
        }
    }
    Ok(())
}

/// Stateful `VLV1` video encoder with delta block-skip and periodic keyframes.
pub struct VideoEncoder {
    width: usize,
    height: usize,
    pw: usize,
    ph: usize,
    quality: u8,
    q_luma: [i32; 64],
    q_chroma: [i32; 64],
    curr_y: Vec<u8>,
    curr_cb: Vec<u8>,
    curr_cr: Vec<u8>,
    prev_y: Vec<u8>,
    prev_cb: Vec<u8>,
    prev_cr: Vec<u8>,
    has_prev: bool,
    frame_idx: u32,
}

impl VideoEncoder {
    pub fn new(width: u32, height: u32, quality: u8) -> VideoEncoder {
        let w = (width.clamp(16, MAX_VIDEO_WIDTH)) as usize;
        let h = (height.clamp(16, MAX_VIDEO_HEIGHT)) as usize;
        let pw = (w + 15) & !15;
        let ph = (h + 15) & !15;
        let q = quality.clamp(10, 95);
        let cw = pw / 2;
        let ch = ph / 2;
        VideoEncoder {
            width: w,
            height: h,
            pw,
            ph,
            quality: q,
            q_luma: build_quant_table(&Q_LUMA, q),
            q_chroma: build_quant_table(&Q_CHROMA, q),
            curr_y: vec![0; pw * ph],
            curr_cb: vec![0; cw * ch],
            curr_cr: vec![0; cw * ch],
            prev_y: vec![0; pw * ph],
            prev_cb: vec![0; cw * ch],
            prev_cr: vec![0; cw * ch],
            has_prev: false,
            frame_idx: 0,
        }
    }

    pub fn reconfigure(&mut self, width: u32, height: u32, quality: u8) {
        let q = quality.clamp(10, 95);
        if self.width != width as usize || self.height != height as usize || self.quality != q {
            *self = VideoEncoder::new(width, height, q);
        }
    }

    /// Encodes a `width * height` BGRA frame (`0xAARRGGBB` `u32`).
    pub fn encode(&mut self, bgra: &[u32], force_keyframe: bool) -> Result<Vec<u8>, String> {
        let expected = self.width * self.height;
        if bgra.len() < expected {
            return Err("input frame smaller than configured dimensions".into());
        }
        bgra_to_yuv420(
            &bgra[..expected],
            self.width,
            self.height,
            self.pw,
            self.ph,
            &mut self.curr_y,
            &mut self.curr_cb,
            &mut self.curr_cr,
        );

        let keyframe = force_keyframe || !self.has_prev || self.frame_idx.is_multiple_of(48);
        let mut out = Vec::with_capacity(expected / 8);
        out.extend_from_slice(VIDEO_MAGIC);
        out.extend_from_slice(&(self.width as u16).to_le_bytes());
        out.extend_from_slice(&(self.height as u16).to_le_bytes());
        out.push(u8::from(keyframe));
        out.push(self.quality);
        out.extend_from_slice(&0u16.to_le_bytes());

        // Slightly tighter delta threshold at higher quality.
        let y_thresh = if self.quality >= 75 { 64 * 2 } else { 64 * 3 };
        let c_thresh = 64 * 2;

        encode_plane(
            &self.curr_y,
            &self.prev_y,
            self.pw,
            self.ph,
            &self.q_luma,
            keyframe,
            y_thresh,
            self.frame_idx,
            &mut out,
        );
        encode_plane(
            &self.curr_cb,
            &self.prev_cb,
            self.pw / 2,
            self.ph / 2,
            &self.q_chroma,
            keyframe,
            c_thresh,
            self.frame_idx,
            &mut out,
        );
        encode_plane(
            &self.curr_cr,
            &self.prev_cr,
            self.pw / 2,
            self.ph / 2,
            &self.q_chroma,
            keyframe,
            c_thresh,
            self.frame_idx,
            &mut out,
        );

        std::mem::swap(&mut self.prev_y, &mut self.curr_y);
        std::mem::swap(&mut self.prev_cb, &mut self.curr_cb);
        std::mem::swap(&mut self.prev_cr, &mut self.curr_cr);
        self.has_prev = true;
        self.frame_idx = self.frame_idx.wrapping_add(1);
        Ok(out)
    }
}

/// Stateful `VLV1` video decoder yielding opaque BGRA frames (`0xFFRRGGBB`).
#[derive(Default)]
pub struct VideoDecoder {
    width: usize,
    height: usize,
    pw: usize,
    ph: usize,
    y: Vec<u8>,
    cb: Vec<u8>,
    cr: Vec<u8>,
    has_frame: bool,
}

impl VideoDecoder {
    pub fn new() -> VideoDecoder {
        VideoDecoder::default()
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<(u32, u32, Vec<u32>), String> {
        if data.len() < 12 {
            return Err("video packet too short".into());
        }
        if &data[0..4] != VIDEO_MAGIC {
            return Err("bad video magic".into());
        }
        let width = u32::from(u16::from_le_bytes([data[4], data[5]]));
        let height = u32::from(u16::from_le_bytes([data[6], data[7]]));
        if width == 0 || height == 0 || width > MAX_VIDEO_WIDTH || height > MAX_VIDEO_HEIGHT {
            return Err(format!("invalid video dimensions: {width}x{height}"));
        }
        let keyframe = data[8] & 1 != 0;
        let quality = data[9].clamp(10, 95);
        let w = width as usize;
        let h = height as usize;
        let pw = (w + 15) & !15;
        let ph = (h + 15) & !15;

        if self.width != w || self.height != h || self.y.len() != pw * ph {
            if !keyframe {
                return Err("delta frame arrived before keyframe".into());
            }
            self.width = w;
            self.height = h;
            self.pw = pw;
            self.ph = ph;
            self.y = vec![16; pw * ph];
            self.cb = vec![128; (pw / 2) * (ph / 2)];
            self.cr = vec![128; (pw / 2) * (ph / 2)];
            self.has_frame = false;
        } else if !keyframe && !self.has_frame {
            return Err("delta frame arrived before keyframe".into());
        }

        let q_luma = build_quant_table(&Q_LUMA, quality);
        let q_chroma = build_quant_table(&Q_CHROMA, quality);
        let mut pos = 12usize;
        decode_plane(data, &mut pos, self.pw, self.ph, &q_luma, keyframe, &mut self.y)?;
        decode_plane(data, &mut pos, self.pw / 2, self.ph / 2, &q_chroma, keyframe, &mut self.cb)?;
        decode_plane(data, &mut pos, self.pw / 2, self.ph / 2, &q_chroma, keyframe, &mut self.cr)?;
        self.has_frame = true;

        let mut bgra = vec![0xFF00_0000u32; w * h];
        yuv420_to_bgra(&self.y, &self.cb, &self.cr, w, h, self.pw, &mut bgra);
        Ok((width, height, bgra))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_frame(w: usize, h: usize, mark_rect: bool) -> Vec<u32> {
        let mut out = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut r = ((x * 255) / w.max(1)) as u32;
                let mut g = ((y * 255) / h.max(1)) as u32;
                let mut b = (((x + y) * 127) / (w + h).max(1)) as u32;
                // Crisp horizontal & vertical HUD-like bars.
                if (16..28).contains(&y) && x >= 24 && x < w.saturating_sub(24) {
                    r = 235;
                    g = 235;
                    b = 240;
                }
                if mark_rect && x >= w / 2 && x < w / 2 + 48 && y >= h / 2 && y < h / 2 + 48 {
                    r = 250;
                    g = 40;
                    b = 40;
                }
                out[y * w + x] = 0xAA00_0000 | (r << 16) | (g << 8) | b;
            }
        }
        out
    }

    fn psnr_db(orig: &[u32], dec: &[u32]) -> f64 {
        let mut mse = 0.0f64;
        let count = (orig.len() * 3) as f64;
        for (&a, &b) in orig.iter().zip(dec.iter()) {
            let dr = ((a >> 16) & 0xFF) as f64 - ((b >> 16) & 0xFF) as f64;
            let dg = ((a >> 8) & 0xFF) as f64 - ((b >> 8) & 0xFF) as f64;
            let db = (a & 0xFF) as f64 - (b & 0xFF) as f64;
            mse += dr * dr + dg * dg + db * db;
        }
        mse /= count;
        if mse <= 1e-9 {
            99.0
        } else {
            10.0 * ((255.0f64 * 255.0) / mse).log10()
        }
    }

    #[test]
    fn adpcm_round_trip_sine_wave() {
        let frames = 960usize; // 20 ms at 48 kHz
        let mut pcm = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / AUDIO_SAMPLE_RATE as f32;
            let l = ((t * 440.0 * std::f32::consts::TAU).sin() * 16000.0) as i16;
            let r = ((t * 660.0 * std::f32::consts::TAU).sin() * 12000.0) as i16;
            pcm.push(l);
            pcm.push(r);
        }
        let encoded = encode_adpcm(&pcm, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE);
        let raw_bytes = pcm.len() * 2;
        assert!(encoded.len() < raw_bytes / 3, "encoded={} raw={raw_bytes}", encoded.len());

        let (rate, ch, decoded) = decode_adpcm(&encoded).unwrap();
        assert_eq!((rate, ch, decoded.len()), (AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, pcm.len()));

        let mut sig = 0.0f64;
        let mut err = 0.0f64;
        for (&s, &d) in pcm.iter().zip(decoded.iter()) {
            sig += f64::from(s) * f64::from(s);
            let diff = f64::from(s) - f64::from(d);
            err += diff * diff;
        }
        let snr = 10.0 * (sig / err.max(1.0)).log10();
        assert!(snr > 25.0, "SNR too low: {snr:.2} dB");
    }

    #[test]
    fn adpcm_rejects_truncated_and_bad_packets() {
        assert!(decode_adpcm(&[]).is_err());
        assert!(decode_adpcm(b"BADHEADER000000").is_err());
        let encoded = encode_adpcm(&[100, -100, 200, -200, 300, -300], 2, 48_000);
        assert!(decode_adpcm(&encoded[..encoded.len() - 1]).is_err());
    }

    #[test]
    fn video_keyframe_round_trip_psnr_and_non_multiple_of_16() {
        for (w, h) in [(320usize, 180usize), (300usize, 170usize)] {
            let src = synthetic_frame(w, h, false);
            let mut enc = VideoEncoder::new(w as u32, h as u32, 65);
            let mut dec = VideoDecoder::new();
            let packet = enc.encode(&src, true).unwrap();
            let raw_bytes = w * h * 4;
            let ratio = raw_bytes as f64 / packet.len() as f64;
            assert!(ratio > 8.0, "{w}x{h} ratio={ratio:.2} packet={}", packet.len());

            let (dw, dh, out) = dec.decode(&packet).unwrap();
            assert_eq!((dw, dh, out.len()), (w as u32, h as u32, w * h));
            assert!(out.iter().all(|px| px >> 24 == 0xFF));
            let psnr = psnr_db(&src, &out);
            assert!(psnr > 28.0, "{w}x{h} PSNR={psnr:.2} dB");
        }
    }

    #[test]
    fn video_delta_frame_skips_unchanged_blocks_and_tracks_changes() {
        let (w, h) = (320usize, 180usize);
        let f1 = synthetic_frame(w, h, false);
        let f3 = synthetic_frame(w, h, true);
        let mut enc = VideoEncoder::new(w as u32, h as u32, 65);
        let mut dec = VideoDecoder::new();

        let p1 = enc.encode(&f1, true).unwrap();
        let (_, _, out1) = dec.decode(&p1).unwrap();

        let p2 = enc.encode(&f1, false).unwrap();
        assert!(p2.len() * 10 < p1.len(), "delta={} key={}", p2.len(), p1.len());
        let (_, _, out2) = dec.decode(&p2).unwrap();
        assert!(psnr_db(&out1, &out2) > 45.0);

        let p3 = enc.encode(&f3, false).unwrap();
        let (_, _, out3) = dec.decode(&p3).unwrap();
        // Verify the red square appeared cleanly in the decoded delta frame.
        let px = out3[(h / 2 + 24) * w + (w / 2 + 24)];
        let r = (px >> 16) & 0xFF;
        let g = (px >> 8) & 0xFF;
        assert!(r > 200 && g < 80, "expected red square pixel, got 0x{px:08X}");
    }

    #[test]
    fn video_decoder_handles_corrupt_and_truncated_data() {
        let mut dec = VideoDecoder::new();
        assert!(dec.decode(&[]).is_err());
        assert!(dec.decode(b"VLV1\x00\x00\x00\x00\x01\x41\x00\x00").is_err());
        assert!(dec.decode(b"VLV1\xff\x7f\xff\x7f\x01\x41\x00\x00").is_err());

        let mut enc = VideoEncoder::new(64, 64, 65);
        let frame = synthetic_frame(64, 64, false);
        let key = enc.encode(&frame, true).unwrap();
        assert!(dec.decode(&key[..key.len() / 2]).is_err());
        let delta = enc.encode(&frame, false).unwrap();
        let mut fresh = VideoDecoder::new();
        assert!(fresh.decode(&delta).is_err());
    }
}
