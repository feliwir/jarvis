//! ONNX files: their weights, and their networks' nodes.
//!
//! An ONNX file is a protocol buffer: a model, holding a graph, holding
//! its weights as *initializers* and its network as *nodes* (an operation,
//! the names of the values it reads and writes, its attributes). A small
//! reader of the protocol buffer's wire format reads them, with no
//! generated code: varints and length-delimited fields, the few fields of
//! `ModelProto`, `GraphProto`, `NodeProto`, `AttributeProto` and
//! `TensorProto` needed. Making a [`Graph`](crate::Graph) of the nodes is
//! the models' business.
//!
//! Float tensors (stored as `raw_data` or as `float_data`) become F32,
//! half floats F16; 64-bit integer tensors (shapes) are kept apart
//! ([`Onnx::ints`]); others are left out.

use std::collections::HashMap;
use std::io;
use std::path::Path;

use super::{TensorInfo, Value, WeightSource};
use crate::DType;

/// `TensorProto.DataType`s read.
const FLOAT: u64 = 1;
const FLOAT16: u64 = 10;
const INT64: u64 = 7;

/// An operation of the network.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub op: String,
    /// The values it reads, by name; "" for an input left out.
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub attributes: HashMap<String, Attribute>,
}

/// A node's attribute.
#[derive(Clone, Debug, PartialEq)]
pub enum Attribute {
    Float(f32),
    Int(i64),
    Text(String),
    Floats(Vec<f32>),
    Ints(Vec<i64>),
}

impl Node {
    pub fn int(&self, name: &str) -> Option<i64> {
        match self.attributes.get(name)? {
            Attribute::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn float(&self, name: &str) -> Option<f32> {
        match self.attributes.get(name)? {
            Attribute::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn ints(&self, name: &str) -> Option<&[i64]> {
        match self.attributes.get(name)? {
            Attribute::Ints(v) => Some(v),
            _ => None,
        }
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        match self.attributes.get(name)? {
            Attribute::Text(v) => Some(v),
            _ => None,
        }
    }
}

/// The weights of an ONNX file, read whole.
pub struct Onnx {
    tensors: Vec<TensorInfo>,
    /// Each tensor's dimensions, as stored (outermost first).
    dims: HashMap<String, Vec<usize>>,
    data: HashMap<String, Vec<u8>>,
    ints: HashMap<String, Vec<i64>>,
    metadata: HashMap<String, Value>,
    /// The network's operations, in an order that computes each value
    /// before it is read.
    pub nodes: Vec<Node>,
    /// The values given to the network (its weights left out) and the
    /// ones it gives, by name.
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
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

/// An initializer read.
enum Initializer {
    /// Its name, dimensions, type, and bytes.
    Floats(String, Vec<usize>, DType, Vec<u8>),
    Ints(String, Vec<i64>),
    Other,
}

/// The varints of a packed field, or the one of a field not packed.
fn varints(value: Field<'_>, out: &mut Vec<i64>) -> io::Result<()> {
    match value {
        Field::Number(n) => out.push(n as i64),
        Field::Bytes(packed) => {
            let mut packed = fields(packed);
            while !packed.bytes.is_empty() {
                out.push(packed.varint()? as i64);
            }
        }
    }
    Ok(())
}

/// The floats (fixed 32 bits) of a packed field, or the one of a field
/// not packed.
fn floats(value: Field<'_>, out: &mut Vec<f32>) {
    match value {
        Field::Number(bits) => out.push(f32::from_bits(bits as u32)),
        Field::Bytes(packed) => out.extend(
            packed
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b)),
        ),
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// One initializer.
fn tensor(bytes: &[u8]) -> io::Result<Initializer> {
    let (mut name, mut dims, mut kind) = (String::new(), Vec::new(), FLOAT);
    let (mut raw, mut floats, mut ints) = (None, Vec::<u8>::new(), Vec::new());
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
            (7, value) => varints(value, &mut ints)?,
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
        INT64 => {
            if let Some(raw) = raw {
                ints = raw
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|b| i64::from_le_bytes(*b))
                    .collect();
            }
            return Ok(Initializer::Ints(name, ints));
        }
        _ => return Ok(Initializer::Other),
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
    Ok(Initializer::Floats(name, dims, dtype, data))
}

fn attribute(bytes: &[u8]) -> io::Result<(String, Option<Attribute>)> {
    let mut name = String::new();
    let (mut f, mut i, mut s) = (None, None, None);
    let (mut fs, mut is) = (Vec::new(), Vec::new());
    let mut kind = 0;
    let mut fields = fields(bytes);
    while let Some((number, value)) = fields.next()? {
        match (number, value) {
            (1, Field::Bytes(t)) => name = text(t),
            (2, Field::Number(bits)) => f = Some(f32::from_bits(bits as u32)),
            (3, Field::Number(n)) => i = Some(n as i64),
            (4, Field::Bytes(t)) => s = Some(text(t)),
            (7, value) => floats(value, &mut fs),
            (8, value) => varints(value, &mut is)?,
            (20, Field::Number(n)) => kind = n,
            _ => {}
        }
    }
    // By its declared type (AttributeProto.AttributeType), else by what
    // it holds.
    let value = match kind {
        1 => f.map(Attribute::Float),
        2 => i.map(Attribute::Int),
        3 => s.map(Attribute::Text),
        6 => Some(Attribute::Floats(fs)),
        7 => Some(Attribute::Ints(is)),
        _ => f
            .map(Attribute::Float)
            .or(i.map(Attribute::Int))
            .or(s.map(Attribute::Text)),
    };
    Ok((name, value))
}

fn node(bytes: &[u8]) -> io::Result<Node> {
    let mut node = Node {
        op: String::new(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        attributes: HashMap::new(),
    };
    let mut fields = fields(bytes);
    while let Some((number, value)) = fields.next()? {
        match (number, value) {
            (1, Field::Bytes(t)) => node.inputs.push(text(t)),
            (2, Field::Bytes(t)) => node.outputs.push(text(t)),
            (4, Field::Bytes(t)) => node.op = text(t),
            (5, Field::Bytes(bytes)) => {
                if let (name, Some(value)) = attribute(bytes)? {
                    node.attributes.insert(name, value);
                }
            }
            _ => {}
        }
    }
    Ok(node)
}

/// A `ValueInfoProto`'s name.
fn value_name(bytes: &[u8]) -> io::Result<String> {
    let mut fields = fields(bytes);
    while let Some((number, value)) = fields.next()? {
        if let (1, Field::Bytes(t)) = (number, value) {
            return Ok(text(t));
        }
    }
    Err(invalid("a value without a name"))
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
            ints: HashMap::new(),
            metadata: HashMap::new(),
            nodes: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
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
        let mut inputs = Vec::new();
        while let Some((number, value)) = graph.next()? {
            let Field::Bytes(bytes) = value else { continue };
            match number {
                1 => onnx.nodes.push(node(bytes)?),
                5 => match tensor(bytes)? {
                    Initializer::Floats(name, dims, dtype, data) => {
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
                    Initializer::Ints(name, ints) => {
                        onnx.ints.insert(name, ints);
                    }
                    Initializer::Other => {}
                },
                11 => inputs.push(value_name(bytes)?),
                12 => onnx.outputs.push(value_name(bytes)?),
                _ => {}
            }
        }
        // Older files list their weights among the inputs too.
        onnx.inputs = inputs
            .into_iter()
            .filter(|name| !onnx.data.contains_key(name) && !onnx.ints.contains_key(name))
            .collect();
        Ok(onnx)
    }

    /// The tensor's dimensions as stored, outermost first (`[outputs,
    /// channels, kh, kw]` for a convolution's kernels).
    pub fn dims(&self, name: &str) -> Option<&[usize]> {
        self.dims.get(name).map(Vec::as_slice)
    }

    /// A 64-bit integer tensor's values (shapes, axes).
    pub fn ints(&self, name: &str) -> Option<&[i64]> {
        self.ints.get(name).map(Vec::as_slice)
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
        // An int64 tensor: kept apart.
        let mut ints = Vec::new();
        varint(2 << 3, &mut ints);
        varint(7, &mut ints);
        let mut packed = Vec::new();
        varint(1, &mut packed);
        varint(300, &mut packed);
        field(7, &packed, &mut ints);
        field(8, b"shape", &mut ints);
        let mut graph = Vec::new();
        for tensor in [&raw, &floats, &ints] {
            field(5, tensor, &mut graph);
        }
        // A node: Conv reading x and w, writing y, with kernel_shape
        // [3, 3] and group 2.
        let mut node = Vec::new();
        field(1, b"x", &mut node);
        field(1, b"w", &mut node);
        field(2, b"y", &mut node);
        field(4, b"Conv", &mut node);
        let mut kernel = Vec::new();
        field(1, b"kernel_shape", &mut kernel);
        let mut three = Vec::new();
        varint(3, &mut three);
        varint(3, &mut three);
        field(8, &three, &mut kernel);
        varint(20 << 3, &mut kernel);
        varint(7, &mut kernel);
        field(5, &kernel, &mut node);
        let mut group = Vec::new();
        field(1, b"group", &mut group);
        varint(3 << 3, &mut group);
        varint(2, &mut group);
        field(5, &group, &mut node);
        field(1, &node, &mut graph);
        // Inputs: x, and w again (older files do so); output y.
        for (number, name) in [(11, &b"x"[..]), (11, b"w"), (12, b"y")] {
            let mut info = Vec::new();
            field(1, name, &mut info);
            field(number, &info, &mut graph);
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
        assert_eq!(onnx.ints("shape"), Some(&[1, 300][..]));
        assert_eq!(onnx.nodes.len(), 1);
        let conv = &onnx.nodes[0];
        assert_eq!((conv.op.as_str(), conv.inputs.len()), ("Conv", 2));
        assert_eq!(conv.ints("kernel_shape"), Some(&[3, 3][..]));
        assert_eq!(conv.int("group"), Some(2));
        assert_eq!(onnx.inputs, ["x"]);
        assert_eq!(onnx.outputs, ["y"]);
        assert_eq!(onnx.metadata("ir_version"), Some(&Value::Int(6)));
        // Cut off: an error, not a panic.
        assert!(Onnx::parse(&model[..model.len() - 3]).is_err());
    }
}
