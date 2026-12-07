//! ONNX files' weights.
//!
//! An ONNX file is a protocol buffer: a model, holding a graph, holding
//! its weights as *initializers*. Only those are read here (the network
//! itself is written as a [`Graph`](crate::Graph) by its model), so a
//! small reader of the protocol buffer's wire format does, with no
//! generated code: varints and length-delimited fields, the few fields of
//! `ModelProto`, `GraphProto` and `TensorProto` that hold weights.
//!
//! Float tensors (stored as `raw_data` or as `float_data`) become F32,
//! half floats F16; tensors of other kinds (shapes, indices) are left out.

use std::collections::HashMap;
use std::io;
use std::path::Path;

use super::{TensorInfo, Value, WeightSource};
use crate::DType;

/// `TensorProto.DataType`s read.
const FLOAT: u64 = 1;
const FLOAT16: u64 = 10;

/// The weights of an ONNX file, read whole.
pub struct Onnx {
    tensors: Vec<TensorInfo>,
    /// Each tensor's dimensions, as stored (outermost first).
    dims: HashMap<String, Vec<usize>>,
    data: HashMap<String, Vec<u8>>,
    metadata: HashMap<String, Value>,
}

fn invalid(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("ONNX: {what}"))
}

/// A protocol buffer's fields, read one at a time.
struct Fields<'a> {
    bytes: &'a [u8],
}

/// A field's value: a whole number (varint and fixed widths) or bytes.
enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

impl<'a> Fields<'a> {
    fn varint(&mut self) -> io::Result<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.bytes.split_first().ok_or_else(|| invalid("cut off"))?;
            self.bytes = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(invalid("a varint too long"))
    }

    fn take(&mut self, len: usize) -> io::Result<&'a [u8]> {
        if len > self.bytes.len() {
            return Err(invalid("cut off"));
        }
        let (taken, rest) = self.bytes.split_at(len);
        self.bytes = rest;
        Ok(taken)
    }

    /// The next field's number and value, if any.
    fn next(&mut self) -> io::Result<Option<(u64, Field<'a>)>> {
        if self.bytes.is_empty() {
            return Ok(None);
        }
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Field::Number(self.varint()?),
            1 => Field::Number(u64::from_le_bytes(self.take(8)?.try_into().unwrap())),
            2 => {
                let len = usize::try_from(self.varint()?).map_err(|_| invalid("too long"))?;
                Field::Bytes(self.take(len)?)
            }
            5 => Field::Number(u64::from(u32::from_le_bytes(
                self.take(4)?.try_into().unwrap(),
            ))),
            kind => return Err(invalid(format!("wire type {kind}"))),
        };
        Ok(Some((key >> 3, value)))
    }
}

fn fields(bytes: &[u8]) -> Fields<'_> {
    Fields { bytes }
}

/// An initializer read: its name, dimensions, type, and bytes.
type Initializer = (String, Vec<usize>, DType, Vec<u8>);

/// One initializer, if F32 or F16.
fn tensor(bytes: &[u8]) -> io::Result<Option<Initializer>> {
    let (mut name, mut dims, mut kind) = (String::new(), Vec::new(), FLOAT);
    let (mut raw, mut floats) = (None, Vec::<u8>::new());
    let mut fields = fields(bytes);
    while let Some((number, value)) = fields.next()? {
        match (number, value) {
            // dims, packed or one at a time.
            (1, Field::Number(n)) => dims.push(n as usize),
            (1, Field::Bytes(packed)) => {
                let mut packed = self::fields(packed);
                while !packed.bytes.is_empty() {
                    dims.push(packed.varint()? as usize);
                }
            }
            (2, Field::Number(n)) => kind = n,
            // float_data: packed, or one at a time (fixed 32 bits).
            (4, Field::Bytes(packed)) => floats.extend_from_slice(packed),
            (4, Field::Number(bits)) => floats.extend_from_slice(&(bits as u32).to_le_bytes()),
            (8, Field::Bytes(text)) => name = String::from_utf8_lossy(text).into_owned(),
            (9, Field::Bytes(bytes)) => raw = Some(bytes),
            // External data, segments: not supported.
            (13 | 14, _) => return Err(invalid(format!("{name}: data outside the file"))),
            _ => {}
        }
    }
    let dtype = match kind {
        FLOAT => DType::F32,
        FLOAT16 => DType::F16,
        _ => return Ok(None),
    };
    let elems: usize = dims.iter().product();
    let data = match raw {
        Some(raw) => raw.to_vec(),
        // float16 without raw data is in int32_data; not used by the
        // files read here.
        None if dtype == DType::F32 => floats,
        None => return Err(invalid(format!("{name}: half floats not as raw data"))),
    };
    if data.len() != elems * if dtype == DType::F32 { 4 } else { 2 } {
        return Err(invalid(format!(
            "{name}: {} bytes for {dims:?} of {dtype:?}",
            data.len()
        )));
    }
    Ok(Some((name, dims, dtype, data)))
}

impl Onnx {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::parse(&std::fs::read(path)?)
    }

    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        let mut onnx = Onnx {
            tensors: Vec::new(),
            dims: HashMap::new(),
            data: HashMap::new(),
            metadata: HashMap::new(),
        };
        let mut graph = None;
        let mut model = fields(bytes);
        while let Some((number, value)) = model.next()? {
            match (number, value) {
                (1, Field::Number(version)) => {
                    onnx.metadata
                        .insert("ir_version".into(), Value::Int(version as i64));
                }
                (2, Field::Bytes(text)) => {
                    onnx.metadata.insert(
                        "producer_name".into(),
                        Value::Text(String::from_utf8_lossy(text).into_owned()),
                    );
                }
                (7, Field::Bytes(bytes)) => graph = Some(bytes),
                _ => {}
            }
        }
        let graph = graph.ok_or_else(|| invalid("no graph"))?;
        let mut graph = fields(graph);
        while let Some((number, value)) = graph.next()? {
            if let (5, Field::Bytes(bytes)) = (number, value)
                && let Some((name, dims, dtype, data)) = tensor(bytes)?
            {
                let cols = dims.last().copied().unwrap_or(1);
                let rows = dims.iter().rev().skip(1).product();
                onnx.tensors.push(TensorInfo {
                    name: name.clone(),
                    dtype,
                    rows,
                    cols,
                });
                onnx.dims.insert(name.clone(), dims);
                onnx.data.insert(name, data);
            }
        }
        Ok(onnx)
    }

    /// The tensor's dimensions as stored, outermost first (`[outputs,
    /// channels, kh, kw]` for a convolution's kernels).
    pub fn dims(&self, name: &str) -> Option<&[usize]> {
        self.dims.get(name).map(Vec::as_slice)
    }

    /// A float tensor's values.
    pub fn floats(&self, name: &str) -> io::Result<Vec<f32>> {
        let info = self
            .tensor(name)
            .ok_or_else(|| invalid(format!("no tensor {name}")))?;
        let data = &self.data[name];
        Ok(match info.dtype {
            DType::F32 => data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect(),
            _ => data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| half::f16::from_le_bytes(*b).to_f32())
                .collect(),
        })
    }
}

impl WeightSource for Onnx {
    fn tensors(&self) -> &[TensorInfo] {
        &self.tensors
    }

    fn metadata(&self, key: &str) -> Option<&Value> {
        self.metadata.get(key)
    }

    fn read(&mut self, name: &str) -> io::Result<Vec<u8>> {
        self.data
            .get(name)
            .cloned()
            .ok_or_else(|| invalid(format!("no tensor {name}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    fn field(number: u64, bytes: &[u8], out: &mut Vec<u8>) {
        varint(number << 3 | 2, out);
        varint(bytes.len() as u64, out);
        out.extend_from_slice(bytes);
    }

    #[test]
    fn initializers_are_read_raw_or_as_floats() {
        // A raw tensor [2, 3], dims packed.
        let mut raw = Vec::new();
        let mut dims = Vec::new();
        varint(2, &mut dims);
        varint(3, &mut dims);
        field(1, &dims, &mut raw);
        varint(2 << 3, &mut raw);
        varint(FLOAT, &mut raw);
        field(8, b"w", &mut raw);
        let values: Vec<u8> = (0..6).flat_map(|i| (i as f32).to_le_bytes()).collect();
        field(9, &values, &mut raw);
        // A float_data tensor [2], dims one at a time.
        let mut floats = Vec::new();
        varint(1 << 3, &mut floats);
        varint(2, &mut floats);
        field(8, b"b", &mut floats);
        let values: Vec<u8> = [0.5f32, -1.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        field(4, &values, &mut floats);
        // An int64 tensor: left out.
        let mut ints = Vec::new();
        varint(2 << 3, &mut ints);
        varint(7, &mut ints);
        field(8, b"shape", &mut ints);
        let mut graph = Vec::new();
        for tensor in [&raw, &floats, &ints] {
            field(5, tensor, &mut graph);
        }
        let mut model = Vec::new();
        varint(1 << 3, &mut model);
        varint(6, &mut model);
        field(7, &graph, &mut model);
        let mut onnx = Onnx::parse(&model).unwrap();
        assert_eq!(onnx.tensors().len(), 2);
        let w = onnx.tensor("w").unwrap();
        assert_eq!((w.rows, w.cols, w.dtype), (2, 3, DType::F32));
        assert_eq!(onnx.dims("w"), Some(&[2, 3][..]));
        assert_eq!(onnx.floats("w").unwrap(), [0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(onnx.floats("b").unwrap(), [0.5, -1.0]);
        assert_eq!(onnx.read("b").unwrap().len(), 8);
        assert!(onnx.tensor("shape").is_none());
        assert_eq!(onnx.metadata("ir_version"), Some(&Value::Int(6)));
        // Cut off: an error, not a panic.
        assert!(Onnx::parse(&model[..model.len() - 3]).is_err());
    }
}
