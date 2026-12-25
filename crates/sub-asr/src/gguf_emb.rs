//! Lazy row-only GGUF `token_embd.weight` lookup (supports Q8_0, F16, F32).
//! Avoids loading the full ~1.24 GB dequantized embedding table into RAM.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const GGML_TYPE_F32: u32 = 0;
const GGML_TYPE_F16: u32 = 1;
const GGML_TYPE_Q8_0: u32 = 8;
const Q8_0_BLOCK_ELEMS: usize = 32;
const Q8_0_BLOCK_BYTES: usize = 34; // 2B f16 scale + 32B i8 quants

pub struct GgufTokenEmbedding {
    file: File,
    data_offset: u64,
    pub n_embd: usize,
    pub n_vocab: usize,
    ggml_type: u32,
    row_bytes: usize,
    cache: HashMap<i32, Vec<f32>>,
}

impl GgufTokenEmbedding {
    pub fn open(gguf_path: &Path) -> Result<Self, String> {
        let file = File::open(gguf_path)
            .map_err(|e| format!("failed to open GGUF {}: {}", gguf_path.display(), e))?;
        let mut r = BufReader::new(file);

        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)
            .map_err(|e| format!("failed to read GGUF magic: {}", e))?;
        if &magic != b"GGUF" {
            return Err("invalid GGUF magic header".to_string());
        }

        let version = read_u32(&mut r)?;
        if !(2..=3).contains(&version) {
            return Err(format!("unsupported GGUF version: {}", version));
        }
        let tensor_count = read_u64(&mut r)?;
        let kv_count = read_u64(&mut r)?;

        let mut alignment: u64 = 32;
        for _ in 0..kv_count {
            let key = read_gguf_string(&mut r)?;
            let val_type = read_u32(&mut r)?;
            if key == "general.alignment" && val_type == 4 {
                let a = read_u32(&mut r)? as u64;
                if a > 0 {
                    alignment = a;
                }
            } else {
                skip_gguf_value(&mut r, val_type)?;
            }
        }

        let mut found: Option<(u64, u64, u32, u64)> = None;
        for _ in 0..tensor_count {
            let name = read_gguf_string(&mut r)?;
            let n_dims = read_u32(&mut r)? as usize;
            let mut dims = [1u64; 4];
            for i in 0..n_dims {
                let d = read_u64(&mut r)?;
                if i < 4 {
                    dims[i] = d;
                }
            }
            let ttype = read_u32(&mut r)?;
            let offset = read_u64(&mut r)?;
            if name == "token_embd.weight" {
                found = Some((dims[0], dims[1], ttype, offset));
            }
        }

        let (n_embd_u64, n_vocab_u64, ggml_type, rel_offset) = found
            .ok_or_else(|| format!("token_embd.weight not found in {}", gguf_path.display()))?;
        let n_embd = n_embd_u64 as usize;
        let n_vocab = n_vocab_u64 as usize;

        let row_bytes = match ggml_type {
            GGML_TYPE_F32 => n_embd * 4,
            GGML_TYPE_F16 => n_embd * 2,
            GGML_TYPE_Q8_0 => {
                if n_embd % Q8_0_BLOCK_ELEMS != 0 {
                    return Err(format!("Q8_0 n_embd {} not divisible by 32", n_embd));
                }
                (n_embd / Q8_0_BLOCK_ELEMS) * Q8_0_BLOCK_BYTES
            }
            other => {
                return Err(format!(
                    "unsupported token_embd.weight ggml type {} in {}",
                    other,
                    gguf_path.display()
                ));
            }
        };

        let cur_pos = r
            .stream_position()
            .map_err(|e| format!("failed to get GGUF position: {}", e))?;
        let data_start = align_up(cur_pos, alignment);
        let data_offset = data_start + rel_offset;

        let file = r.into_inner();
        Ok(Self {
            file,
            data_offset,
            n_embd,
            n_vocab,
            ggml_type,
            row_bytes,
            cache: HashMap::with_capacity(256),
        })
    }

    pub fn lookup(&mut self, token_ids: &[i32]) -> Result<Vec<f32>, String> {
        let mut out = vec![0.0f32; token_ids.len() * self.n_embd];
        let mut raw_buf = vec![0u8; self.row_bytes];

        for (i, &tid) in token_ids.iter().enumerate() {
            let dst = &mut out[i * self.n_embd..(i + 1) * self.n_embd];
            if let Some(cached) = self.cache.get(&tid) {
                dst.copy_from_slice(cached);
                continue;
            }
            if tid < 0 || (tid as usize) >= self.n_vocab {
                return Err(format!(
                    "token id {} out of vocab range [0, {})",
                    tid, self.n_vocab
                ));
            }

            let pos = self.data_offset + (tid as u64) * (self.row_bytes as u64);
            self.file
                .seek(SeekFrom::Start(pos))
                .map_err(|e| format!("seek token {} failed: {}", tid, e))?;
            self.file
                .read_exact(&mut raw_buf)
                .map_err(|e| format!("read token {} failed: {}", tid, e))?;

            let mut row = vec![0.0f32; self.n_embd];
            match self.ggml_type {
                GGML_TYPE_F32 => {
                    for j in 0..self.n_embd {
                        let b = &raw_buf[j * 4..j * 4 + 4];
                        row[j] = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    }
                }
                GGML_TYPE_F16 => {
                    for j in 0..self.n_embd {
                        let h = u16::from_le_bytes([raw_buf[j * 2], raw_buf[j * 2 + 1]]);
                        row[j] = f16_to_f32(h);
                    }
                }
                GGML_TYPE_Q8_0 => {
                    let blocks = self.n_embd / Q8_0_BLOCK_ELEMS;
                    for b_idx in 0..blocks {
                        let base = b_idx * Q8_0_BLOCK_BYTES;
                        let h = u16::from_le_bytes([raw_buf[base], raw_buf[base + 1]]);
                        let scale = f16_to_f32(h);
                        let dst_base = b_idx * Q8_0_BLOCK_ELEMS;
                        for k in 0..Q8_0_BLOCK_ELEMS {
                            let q = raw_buf[base + 2 + k] as i8;
                            row[dst_base + k] = scale * (q as f32);
                        }
                    }
                }
                _ => unreachable!(),
            }

            dst.copy_from_slice(&row);
            if self.cache.len() < 2048 {
                self.cache.insert(tid, row);
            }
        }

        Ok(out)
    }
}

pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) & 1) as u32;
    let exp = ((h >> 10) & 0x1F) as u32;
    let mant = (h & 0x03FF) as u32;

    let bits = if exp == 0 {
        if mant == 0 {
            sign << 31
        } else {
            // Subnormal half-float
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            let f_exp = ((e + 127) as u32) << 23;
            let f_mant = m << 13;
            (sign << 31) | f_exp | f_mant
        }
    } else if exp == 31 {
        // Inf or NaN
        (sign << 31) | (0xFF << 23) | (mant << 13)
    } else {
        let f_exp = (exp + (127 - 15)) << 23;
        let f_mant = mant << 13;
        (sign << 31) | f_exp | f_mant
    };

    f32::from_bits(bits)
}

fn align_up(pos: u64, align: u64) -> u64 {
    if align == 0 {
        return pos;
    }
    let rem = pos % align;
    if rem == 0 {
        pos
    } else {
        pos + (align - rem)
    }
}

fn read_u32<R: Read>(r: &mut R) -> Result<u32, String> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).map_err(|e| format!("eof u32: {}", e))?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64<R: Read>(r: &mut R) -> Result<u64, String> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).map_err(|e| format!("eof u64: {}", e))?;
    Ok(u64::from_le_bytes(b))
}

fn skip_bytes<R: Read + Seek>(r: &mut R, n: u64) -> Result<(), String> {
    r.seek(SeekFrom::Current(n as i64))
        .map(|_| ())
        .map_err(|e| format!("seek skip {} failed: {}", n, e))
}

fn read_gguf_string<R: Read>(r: &mut R) -> Result<String, String> {
    let len = read_u64(r)? as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)
        .map_err(|e| format!("eof string({}): {}", len, e))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn skip_gguf_value<R: Read + Seek>(r: &mut R, val_type: u32) -> Result<(), String> {
    match val_type {
        0 | 1 | 7 => skip_bytes(r, 1),          // UINT8, INT8, BOOL
        2 | 3 => skip_bytes(r, 2),              // UINT16, INT16
        4 | 5 | 6 => skip_bytes(r, 4),          // UINT32, INT32, FLOAT32
        10 | 11 | 12 => skip_bytes(r, 8),       // UINT64, INT64, FLOAT64
        8 => {
            let len = read_u64(r)?;
            skip_bytes(r, len)
        }
        9 => {
            let elem_type = read_u32(r)?;
            let count = read_u64(r)?;
            for _ in 0..count {
                skip_gguf_value(r, elem_type)?;
            }
            Ok(())
        }
        other => Err(format!("unknown GGUF metadata value type {}", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_conversion_accuracy() {
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0xBC00), -1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0x0000), 0.0);
    }
}
