//! Seeing: SmolVLM's vision encoder, which turns a picture into
//! embeddings its language model reads in place of tokens.
//!
//! The weights are an "mmproj" GGUF as llama.cpp's converter writes it
//! (`general.architecture = clip`, `clip.projector_type = idefics3`):
//!
//! 1. The picture, resized to `image` × `image` pixels (512) and scaled to
//!    −1..1, is cut into patches of `patch` × `patch` (16) on the
//!    processor; the patch embedding (a convolution with a stride of its
//!    size) is then a plain product, plus position embeddings.
//! 2. SigLIP's encoder: `layers` (12) pre-norm transformer layers whose
//!    attention sees every patch (not causal), a GELU (tanh) MLP, and a
//!    norm after the last.
//! 3. The idefics3 connector: a pixel shuffle that gathers each `scale`
//!    × `scale` (4 × 4) block of patches into one row (1024 patches to 64
//!    rows of 16 × 768), and a linear projection to the language model's
//!    width (960).
//!
//! Only the whole picture is seen, at 512 × 512: 64 embeddings. SmolVLM
//! can also read tiles of a large picture for detail; that comes later.

use tensor::source::WeightSource;
use tensor::{Backend, CacheInfo, Graph, Shape, Var, WeightInfo};

use crate::{Error, error};

/// The encoder's dimensions, from the mmproj's metadata.
#[derive(Clone, Debug)]
pub struct VisionConfig {
    /// The side of the square picture it sees, in pixels.
    pub image: usize,
    pub patch: usize,
    pub dim: usize,
    pub layers: usize,
    pub heads: usize,
    pub eps: f32,
    /// Patches gathered into one embedding along each side.
    pub scale: usize,
    /// The language model's width, which the embeddings have.
    pub out_dim: usize,
    pub mean: [f32; 3],
    pub std: [f32; 3],
}

impl VisionConfig {
    pub fn from_source(source: &impl WeightSource) -> Result<Self, Error> {
        let kind = source
            .metadata("clip.projector_type")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if kind != "idefics3" {
            return Err(error(format!(
                "projector {kind:?} is not supported (only idefics3: SmolVLM)"
            )));
        }
        let int = |key: &str| {
            source
                .metadata(key)
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .ok_or_else(|| error(format!("no {key}")))
        };
        let triple = |key: &str, default: f32| -> [f32; 3] {
            let list = source.metadata(key).and_then(|v| v.as_list());
            let mut out = [default; 3];
            if let Some(list) = list {
                for (o, v) in out.iter_mut().zip(list) {
                    *o = v.as_f64().unwrap_or(default as f64) as f32;
                }
            }
            out
        };
        let projection = source
            .tensor("mm.model.fc.weight")
            .ok_or_else(|| error("no mm.model.fc.weight"))?;
        Ok(Self {
            image: int("clip.vision.image_size")?,
            patch: int("clip.vision.patch_size")?,
            dim: int("clip.vision.embedding_length")?,
            layers: int("clip.vision.block_count")?,
            heads: int("clip.vision.attention.head_count")?,
            eps: source
                .metadata("clip.vision.attention.layer_norm_epsilon")
                .and_then(|v| v.as_f64())
                .unwrap_or(1e-6) as f32,
            scale: int("clip.vision.projector.scale_factor")?,
            out_dim: projection.rows,
            mean: triple("clip.vision.image_mean", 0.5),
            std: triple("clip.vision.image_std", 0.5),
        })
    }

    /// Patches along each side.
    pub fn side(&self) -> usize {
        self.image / self.patch
    }

    /// Embeddings a picture becomes.
    pub fn tokens(&self) -> usize {
        (self.side() / self.scale).pow(2)
    }
}

struct Layer<B: Backend> {
    ln1: [B::Weight; 2],
    q: [B::Weight; 2],
    k: [B::Weight; 2],
    v: [B::Weight; 2],
    out: [B::Weight; 2],
    ln2: [B::Weight; 2],
    /// The MLP's first layer (to the wider width) and second.
    fc1: [B::Weight; 2],
    fc2: [B::Weight; 2],
}

/// SmolVLM's vision encoder and connector, on a backend.
pub struct Vision<B: Backend> {
    pub config: VisionConfig,
    patch: [B::Weight; 2],
    position: B::Weight,
    layers: Vec<Layer<B>>,
    post_ln: [B::Weight; 2],
    projection: B::Weight,
}

impl<B: Backend> Vision<B>
where
    B::Weight: WeightInfo,
    B::Cache: CacheInfo,
{
    /// Reads the encoder in `source` (an mmproj GGUF) onto `backend`.
    pub fn load(backend: &B, source: &mut impl WeightSource) -> Result<Self, Error> {
        let config = VisionConfig::from_source(source)?;
        let mut upload = |name: &str, shape: Option<(usize, usize)>| -> Result<B::Weight, Error> {
            let info = source
                .tensor(name)
                .ok_or_else(|| error(format!("no {name}")))?
                .clone();
            let bytes = source
                .read(name)
                .map_err(|e| error(format!("{name}: {e}")))?;
            let (rows, cols) = shape.unwrap_or((info.rows, info.cols));
            if rows * cols != info.rows * info.cols {
                return Err(error(format!("{name} is not {rows} × {cols}")));
            }
            Ok(backend.upload(info.dtype, rows, cols, &bytes))
        };
        let d = config.dim;
        let p = config.patch;
        // The convolution's kernels, one per output channel, each
        // `[channel][y][x]`: a matrix of `d` rows.
        let patch = [
            upload("v.patch_embd.weight", Some((d, 3 * p * p)))?,
            upload("v.patch_embd.bias", None)?,
        ];
        let position = upload("v.position_embd.weight", None)?;
        let mut pair = |name: &str| -> Result<[B::Weight; 2], Error> {
            Ok([
                upload(&format!("{name}.weight"), None)?,
                upload(&format!("{name}.bias"), None)?,
            ])
        };
        let mut layers = Vec::with_capacity(config.layers);
        for i in 0..config.layers {
            let mut weights = |what: &str| pair(&format!("v.blk.{i}.{what}"));
            let up = weights("ffn_up")?;
            let down = weights("ffn_down")?;
            // Converters have named the MLP's two layers either way
            // round: the first is the one that reads `dim` columns.
            let (fc1, fc2) = if up[0].dims().1 == d {
                (up, down)
            } else {
                (down, up)
            };
            layers.push(Layer {
                ln1: weights("ln1")?,
                q: weights("attn_q")?,
                k: weights("attn_k")?,
                v: weights("attn_v")?,
                out: weights("attn_out")?,
                ln2: weights("ln2")?,
                fc1,
                fc2,
            });
        }
        let post_ln = pair("v.post_ln")?;
        let projection = upload("mm.model.fc.weight", None)?;
        let vision = Self {
            config,
            patch,
            position,
            layers,
            post_ln,
            projection,
        };
        let c = &vision.config;
        let (rows, cols) = vision.projection.dims();
        if cols != c.dim * c.scale * c.scale || vision.position.dims() != (c.side() * c.side(), d) {
            return Err(error(format!(
                "the projection ({rows} × {cols}) or positions do not fit {c:?}"
            )));
        }
        Ok(vision)
    }

    /// The embeddings of a picture, `config.tokens() × config.out_dim`,
    /// row after row. `rgb` is `width × height` pixels of red, green and
    /// blue; it is resized to the square the encoder sees.
    pub fn embed(&self, backend: &B, rgb: &[u8], width: usize, height: usize) -> Vec<f32> {
        let c = &self.config;
        assert_eq!(rgb.len(), width * height * 3, "pixels");
        let square = resize(rgb, width, height, c.image, c.image);
        let patches = patches(&square, c);
        let encoded = self.encode(backend, &patches);
        let shuffled = pixel_shuffle(&encoded, c.side(), c.dim, c.scale);
        self.project(backend, &shuffled)
    }

    /// SigLIP over the patches (`side² × 3·patch²`): `side² × dim`.
    fn encode(&self, backend: &B, patches: &[f32]) -> Vec<f32> {
        let c = &self.config;
        let n = c.side() * c.side();
        let head_dim = c.dim / c.heads;
        // Each layer's keys and values, for the attention to read.
        let caches: Vec<(B::Cache, B::Cache)> = (0..c.layers)
            .map(|_| {
                let shape = Shape([c.heads, n, head_dim]);
                (backend.cache(shape), backend.cache(shape))
            })
            .collect();
        let mut g = Graph::new();
        let x = g.input(Shape([1, n, 3 * c.patch * c.patch]));
        let norm = |g: &mut Graph<'_, B>, x| g.layer_norm(x, c.eps);
        let heads_first = |g: &mut Graph<'_, B>, x: Var| {
            let x = g.reshape(x, Shape([n, c.heads, head_dim]));
            g.swap_batch_rows(x)
        };
        let mut x = linear(&mut g, x, &self.patch);
        let position = g.weight(&self.position);
        x = g.add(x, position);
        let scale = 1.0 / (head_dim as f32).sqrt();
        for (layer, (keys, values)) in self.layers.iter().zip(&caches) {
            let h = norm(&mut g, x);
            let h = affine(&mut g, h, &layer.ln1);
            let q = linear(&mut g, h, &layer.q);
            let k = linear(&mut g, h, &layer.k);
            let v = linear(&mut g, h, &layer.v);
            let q = heads_first(&mut g, q);
            let k = heads_first(&mut g, k);
            let v = heads_first(&mut g, v);
            g.write_cache(keys, k, 0);
            g.write_cache(values, v, 0);
            let attended = g.attention(q, keys, values, n, None, scale);
            let attended = linear(&mut g, attended, &layer.out);
            x = g.add(x, attended);
            let h = norm(&mut g, x);
            let h = affine(&mut g, h, &layer.ln2);
            let h = linear(&mut g, h, &layer.fc1);
            let h = g.gelu(h);
            let h = linear(&mut g, h, &layer.fc2);
            x = g.add(x, h);
        }
        let x = norm(&mut g, x);
        let x = affine(&mut g, x, &self.post_ln);
        g.output(x);
        backend.run(&g, &[patches]).remove(0)
    }

    /// The connector's projection of the shuffled rows.
    fn project(&self, backend: &B, rows: &[f32]) -> Vec<f32> {
        let c = &self.config;
        let mut g = Graph::new();
        let x = g.input(Shape([1, c.tokens(), c.dim * c.scale * c.scale]));
        let y = g.matmul(x, &self.projection);
        g.output(y);
        backend.run(&g, &[rows]).remove(0)
    }
}

/// `x` times `w`, plus `b`, element by element (a norm's weights).
fn affine<'a, B: Backend>(g: &mut Graph<'a, B>, x: Var, [w, b]: &'a [B::Weight; 2]) -> Var
where
    B::Weight: WeightInfo,
    B::Cache: CacheInfo,
{
    let w = g.weight(w);
    let x = g.mul(x, w);
    let b = g.weight(b);
    g.add(x, b)
}

/// A linear layer: `x` by the weights `w`, plus the bias `b`.
fn linear<'a, B: Backend>(g: &mut Graph<'a, B>, x: Var, [w, b]: &'a [B::Weight; 2]) -> Var
where
    B::Weight: WeightInfo,
    B::Cache: CacheInfo,
{
    let x = g.matmul(x, w);
    let b = g.weight(b);
    g.add(x, b)
}

/// The picture as patches: one row per patch, left to right and top to
/// bottom, each `[channel][y][x]` of values scaled by the mean and
/// deviation.
fn patches(square: &[u8], c: &VisionConfig) -> Vec<f32> {
    let (side, p) = (c.side(), c.patch);
    let mut out = Vec::with_capacity(side * side * 3 * p * p);
    for py in 0..side {
        for px in 0..side {
            for channel in 0..3 {
                for y in 0..p {
                    for x in 0..p {
                        let at = ((py * p + y) * c.image + px * p + x) * 3 + channel;
                        let value = square[at] as f32 / 255.0;
                        out.push((value - c.mean[channel]) / c.std[channel]);
                    }
                }
            }
        }
    }
    out
}

/// Idefics3's pixel shuffle: the `side × side` grid of `dim`-wide rows
/// becomes `(side / scale)²` rows, each gathering a `scale × scale` block,
/// row of the block after row, each of `dim` values.
pub fn pixel_shuffle(x: &[f32], side: usize, dim: usize, scale: usize) -> Vec<f32> {
    assert_eq!(x.len(), side * side * dim);
    let blocks = side / scale;
    let mut out = Vec::with_capacity(x.len());
    for by in 0..blocks {
        for bx in 0..blocks {
            for y in 0..scale {
                for xx in 0..scale {
                    let at = ((by * scale + y) * side + bx * scale + xx) * dim;
                    out.extend_from_slice(&x[at..at + dim]);
                }
            }
        }
    }
    out
}

/// `rgb` (`width × height`) resized to `to_width × to_height`, with a
/// triangle filter as wide as the step (so shrinking averages, as
/// Pillow's bilinear resize does).
pub fn resize(
    rgb: &[u8],
    width: usize,
    height: usize,
    to_width: usize,
    to_height: usize,
) -> Vec<u8> {
    let rows = resample_rows(rgb, width, height, to_width);
    // Columns: the same on the transposed picture.
    let transposed = transpose(&rows, to_width, height);
    let columns = resample_rows(&transposed, height, to_width, to_height);
    transpose(&columns, to_height, to_width)
}

/// Each row of `rgb` (`width` wide, `height` rows) resampled to `to`
/// pixels.
fn resample_rows(rgb: &[u8], width: usize, height: usize, to: usize) -> Vec<u8> {
    let ratio = width as f32 / to as f32;
    let support = ratio.max(1.0);
    // Each output pixel's first source pixel and weights.
    let taps: Vec<(usize, Vec<f32>)> = (0..to)
        .map(|i| {
            let center = (i as f32 + 0.5) * ratio;
            let first = (center - support).floor().max(0.0) as usize;
            let last = ((center + support).ceil() as usize).min(width);
            let mut weights: Vec<f32> = (first..last)
                .map(|j| (1.0 - ((j as f32 + 0.5 - center) / support).abs()).max(0.0))
                .collect();
            let sum: f32 = weights.iter().sum();
            if sum > 0.0 {
                weights.iter_mut().for_each(|w| *w /= sum);
            }
            (first, weights)
        })
        .collect();
    let mut out = vec![0u8; to * height * 3];
    for y in 0..height {
        let row = &rgb[y * width * 3..(y + 1) * width * 3];
        for (i, (first, weights)) in taps.iter().enumerate() {
            for channel in 0..3 {
                let value: f32 = weights
                    .iter()
                    .enumerate()
                    .map(|(k, w)| w * row[(first + k) * 3 + channel] as f32)
                    .sum();
                out[(y * to + i) * 3 + channel] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn transpose(rgb: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; rgb.len()];
    for y in 0..height {
        for x in 0..width {
            let from = (y * width + x) * 3;
            let to = (x * height + y) * 3;
            out[to..to + 3].copy_from_slice(&rgb[from..from + 3]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shuffle_gathers_blocks_of_patches() {
        // A 4 × 4 grid of one-wide rows numbered by place, blocks of 2.
        let x: Vec<f32> = (0..16).map(|i| i as f32).collect();
        let out = pixel_shuffle(&x, 4, 1, 2);
        assert_eq!(
            out,
            [
                0., 1., 4., 5., 2., 3., 6., 7., 8., 9., 12., 13., 10., 11., 14., 15.
            ]
        );
    }

    #[test]
    fn resizing_keeps_flat_colours_and_averages_when_shrinking() {
        let red: Vec<u8> = (0..7 * 5).flat_map(|_| [200u8, 10, 30]).collect();
        let out = resize(&red, 7, 5, 16, 16);
        assert!(out.chunks(3).all(|p| p == [200, 10, 30]));
        // Stripes one pixel wide, black and white, become grey.
        let stripes: Vec<u8> = (0..8 * 8)
            .flat_map(|i| if i % 2 == 0 { [0u8; 3] } else { [255u8; 3] })
            .collect();
        let out = resize(&stripes, 8, 8, 2, 2);
        assert!(out.iter().all(|&v| (110..=145).contains(&v)), "{out:?}");
    }
}
