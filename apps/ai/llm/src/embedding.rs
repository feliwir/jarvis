//! Token embeddings kept quantised, as in the model file: a token's row is
//! dequantised when it is looked up. candle's `Embedding` holds the whole
//! table in f32 instead, four to eight times its size (1.5 GB for
//! Qwen3-4B's 151936 tokens of 2560 numbers).

use std::sync::Arc;

use candle_core::quantized::{QTensor, ggml_file::qtensor_from_ggml};
use candle_core::{Device, Result, Tensor};

#[derive(Debug, Clone)]
pub struct QuantizedEmbedding {
    table: Arc<QTensor>,
    width: usize,
    device: Device,
}

impl QuantizedEmbedding {
    /// `table` is (tokens, width).
    pub fn new(table: Arc<QTensor>, device: &Device) -> Result<Self> {
        let (_, width) = table.shape().dims2()?;
        if width % table.dtype().block_size() != 0 {
            candle_core::bail!("embedding rows of {width} do not fill whole blocks");
        }
        Ok(Self {
            table,
            width,
            device: device.clone(),
        })
    }

    /// The rows of `ids` (u32, any shape), as f32: shape `ids` + (width).
    pub fn forward(&self, ids: &Tensor) -> Result<Tensor> {
        let dtype = self.table.dtype();
        let row_bytes = self.width / dtype.block_size() * dtype.type_size();
        let data = self.table.data()?;
        let mut rows = Vec::new();
        for id in ids.flatten_all()?.to_vec1::<u32>()? {
            let start = id as usize * row_bytes;
            let Some(bytes) = data.get(start..start + row_bytes) else {
                candle_core::bail!("token {id} is not in the embedding table");
            };
            let row = qtensor_from_ggml(dtype, bytes, vec![1, self.width], &self.device)?;
            rows.push(row.dequantize(&self.device)?);
        }
        let mut shape = ids.dims().to_vec();
        shape.push(self.width);
        Tensor::cat(&rows, 0)?.reshape(shape)
    }
}
