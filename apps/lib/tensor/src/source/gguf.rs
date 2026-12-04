//! GGUF files (llama.cpp's format): metadata, then tensors in their
//! quantized formats. The header is parsed by `gguf-rs-lib`; tensor data
//! is read here, straight from the file, only when asked for.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use gguf_rs_lib::prelude::{GGUFFileReader, MetadataValue};

use super::{TensorInfo, Value, WeightSource};
use crate::DType;

/// An open GGUF file.
pub struct Gguf {
    file: File,
    tensors: Vec<TensorInfo>,
    /// Where each tensor's bytes start, and how many there are.
    places: HashMap<String, (u64, usize)>,
    metadata: HashMap<String, Value>,
}

fn convert(value: &MetadataValue) -> Value {
    if let Some(text) = value.as_str() {
        return Value::Text(text.to_string());
    }
    if let Some(flag) = value.as_bool() {
        return Value::Bool(flag);
    }
    match value {
        MetadataValue::Array(array) => Value::List(array.iter().map(convert).collect()),
        MetadataValue::F32(_) | MetadataValue::F64(_) => {
            Value::Float(value.as_f64().unwrap_or(f64::NAN))
        }
        _ => match value.as_i64() {
            Some(v) => Value::Int(v),
            None => Value::Int(value.as_u64().map_or(i64::MAX, |v| v as i64)),
        },
    }
}

fn invalid(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

impl Gguf {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let reader = GGUFFileReader::new(BufReader::new(File::open(&path)?)).map_err(invalid)?;
        let base = reader.tensor_data_offset();
        let mut tensors = Vec::new();
        let mut places = HashMap::new();
        for info in reader.tensor_infos() {
            let id = info.tensor_type() as u32;
            let dtype = DType::from_gguf_id(id)
                .ok_or_else(|| invalid(format!("{}: format {id} not supported", info.name())))?;
            let dims = info.shape().dims();
            let cols = *dims
                .first()
                .ok_or_else(|| invalid("a tensor without dimensions"))?
                as usize;
            let rows = dims[1..].iter().product::<u64>() as usize;
            let size = dtype
                .bytes(rows * cols)
                .ok_or_else(|| invalid(format!("{}: not whole blocks", info.name())))?;
            places.insert(info.name().to_string(), (base + info.data_offset(), size));
            tensors.push(TensorInfo {
                name: info.name().to_string(),
                dtype,
                rows,
                cols,
            });
        }
        let metadata = reader
            .metadata()
            .iter()
            .map(|(key, value)| (key.clone(), convert(value)))
            .collect();
        Ok(Self {
            file: File::open(path)?,
            tensors,
            places,
            metadata,
        })
    }
}

impl WeightSource for Gguf {
    fn tensors(&self) -> &[TensorInfo] {
        &self.tensors
    }

    fn metadata(&self, key: &str) -> Option<&Value> {
        self.metadata.get(key)
    }

    fn read(&mut self, name: &str) -> io::Result<Vec<u8>> {
        let &(offset, size) = self
            .places
            .get(name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, name.to_string()))?;
        let mut bytes = vec![0u8; size];
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}
