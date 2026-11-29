// Local static embedders: Model2Vec (safetensors + tokenizer.json) or a built-in hashed n-gram embedder.

use anyhow::Context;
use std::path::Path;

pub trait Embedder: Send + Sync {
    fn dim(&self) -> usize;
    fn name(&self) -> &str;
    /// Returns L2-normalised vectors, one per input.
    fn embed(&self, texts: &[&str]) -> Vec<Vec<f32>>;
}

pub fn load(model_dir: Option<&Path>, hash_dim: usize) -> anyhow::Result<Box<dyn Embedder>> {
    match model_dir {
        Some(d) => Ok(Box::new(Model2Vec::load(d)?)),
        None => Ok(Box::new(HashEmbedder {
            dim: hash_dim.max(64),
        })),
    }
}

fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

/// Model2Vec static embeddings: mean of per-token vectors from a distilled embedding table.
pub struct Model2Vec {
    tokenizer: tokenizers::Tokenizer,
    table: Vec<f32>,
    dim: usize,
    vocab: usize,
    name: String,
}

impl Model2Vec {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let tokenizer = tokenizers::Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| anyhow::anyhow!("tokenizer: {e}"))?;
        let bytes = std::fs::read(dir.join("model.safetensors")).context("model.safetensors")?;
        let st = safetensors::SafeTensors::deserialize(&bytes)?;
        let t = st.tensor("embeddings").context("tensor 'embeddings'")?;
        let shape = t.shape();
        anyhow::ensure!(shape.len() == 2, "embeddings must be 2-D");
        let (vocab, dim) = (shape[0], shape[1]);
        let data = t.data();
        let table: Vec<f32> = match t.dtype() {
            safetensors::Dtype::F32 => data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect(),
            safetensors::Dtype::F16 => data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| f16_to_f32(u16::from_le_bytes([b[0], b[1]])))
                .collect(),
            d => anyhow::bail!("unsupported dtype {d:?}"),
        };
        Ok(Self {
            tokenizer,
            table,
            dim,
            vocab,
            name: format!("model2vec:{}", dir.display()),
        })
    }
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x3ff) as u32;
    let bits = match exp {
        0 if mant == 0 => sign,
        0 => {
            // Subnormal: renormalise.
            let mut e = 127 - 15 + 1;
            let mut m = mant;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
        31 => sign | 0x7f80_0000 | (mant << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (mant << 13),
    };
    f32::from_bits(bits)
}

impl Embedder for Model2Vec {
    fn dim(&self) -> usize {
        self.dim
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn embed(&self, texts: &[&str]) -> Vec<Vec<f32>> {
        let encs = self
            .tokenizer
            .encode_batch(texts.to_vec(), false)
            .unwrap_or_default();
        texts
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let mut v = vec![0f32; self.dim];
                let ids = encs.get(i).map(|e| e.get_ids()).unwrap_or(&[]);
                let mut n = 0;
                for &id in ids.iter().take(512) {
                    let id = id as usize;
                    if id < self.vocab {
                        let row = &self.table[id * self.dim..(id + 1) * self.dim];
                        v.iter_mut().zip(row).for_each(|(a, b)| *a += b);
                        n += 1;
                    }
                }
                if n > 0 {
                    normalize(&mut v);
                }
                v
            })
            .collect()
    }
}

/// Feature-hashed word unigrams, word bigrams and character trigrams with signed buckets and log-tf.
/// Captures lexical and morphological overlap with zero downloads; Model2Vec is preferred for true semantics.
pub struct HashEmbedder {
    dim: usize,
}

fn fnv(bytes: &[u8], seed: u64) -> u64 {
    let mut h = 0xcbf29ce484222325u64 ^ seed;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl HashEmbedder {
    fn add(&self, v: &mut [f32], feat: &[u8], seed: u64, w: f32) {
        let h = fnv(feat, seed);
        let idx = (h % self.dim as u64) as usize;
        v[idx] += if h >> 63 == 1 { w } else { -w };
    }
}

impl Embedder for HashEmbedder {
    fn dim(&self) -> usize {
        self.dim
    }
    fn name(&self) -> &str {
        "hash-ngram"
    }
    fn embed(&self, texts: &[&str]) -> Vec<Vec<f32>> {
        texts
            .iter()
            .map(|t| {
                let mut v = vec![0f32; self.dim];
                let lower = t.to_lowercase();
                let words: Vec<&str> = lower
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .collect();
                for (i, w) in words.iter().enumerate() {
                    self.add(&mut v, w.as_bytes(), 1, 1.0);
                    if let Some(n) = words.get(i + 1) {
                        self.add(&mut v, format!("{w} {n}").as_bytes(), 2, 0.7);
                    }
                    let padded: Vec<u8> = [b"<", w.as_bytes(), b">"].concat();
                    for g in padded.windows(3) {
                        self.add(&mut v, g, 3, 0.35);
                    }
                }
                v.iter_mut()
                    .for_each(|x| *x = x.signum() * (1.0 + x.abs()).ln());
                normalize(&mut v);
                v
            })
            .collect()
    }
}
