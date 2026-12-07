//! Where weights come from.
//!
//! A [`WeightSource`] names tensors and hands out their bytes in their
//! stored format; a model asks it for what it needs and uploads that to a
//! backend. [`gguf`] reads GGUF files (language models), [`onnx`] the
//! weights of ONNX files (small vision networks); others (safetensors)
//! would be more implementations of the same trait.

pub mod gguf;
pub mod onnx;

use std::io;

use crate::DType;

/// A tensor a source holds.
#[derive(Clone, Debug)]
pub struct TensorInfo {
    pub name: String,
    pub dtype: DType,
    /// Rows and columns: the innermost (contiguous) dimension last. Higher
    /// dimensions are folded into the rows.
    pub rows: usize,
    pub cols: usize,
}

/// A value from a source's metadata.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
    List(Vec<Value>),
}

impl Value {
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Value::Int(v) => u64::try_from(v).ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Float(v) => Some(v),
            Value::Int(v) => Some(v as f64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(list) => Some(list),
            _ => None,
        }
    }
}

/// Weights and what is known about them.
pub trait WeightSource {
    fn tensors(&self) -> &[TensorInfo];
    fn tensor(&self, name: &str) -> Option<&TensorInfo> {
        self.tensors().iter().find(|tensor| tensor.name == name)
    }
    fn metadata(&self, key: &str) -> Option<&Value>;
    /// The tensor's bytes, as stored.
    fn read(&mut self, name: &str) -> io::Result<Vec<u8>>;
}
