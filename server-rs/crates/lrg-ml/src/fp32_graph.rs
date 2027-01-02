//! Turns an fp16 graph into one that computes in fp32 and converts each weight
//! just before its use.
//!
//! onnxruntime's CPU kernels mostly compute in fp32, so given an fp16 graph it
//! inserts the conversions itself. It runs them all at the start of every
//! inference: the text tower's 1.4 GB of weights became 2.8 GB, for each search
//! term, and 1.1 GB of that was the whole word table for the few rows a term
//! needs. Two things fix it:
//!
//! - The conversions are in the graph, and come *first* in its list of nodes.
//!   onnxruntime orders its work from the output backwards and among the inputs
//!   of a node finishes those with the highest index first, so a conversion at
//!   the front of the list runs right before the node that wants the weight.
//! - A table that is only looked up (`Gather`) is converted after the lookup.
//!
//! The session has to be built without constant folding, which would do all the
//! conversions ahead of time and keep the results.

use std::collections::{BTreeSet, HashMap};
use std::io;

use half::f16;

use crate::onnx_wire::{fields, invalid, put_bytes, put_number, Field};

// Field numbers and enum values of onnx.proto.
pub(crate) const MODEL_GRAPH: u64 = 7;
pub(crate) const GRAPH_NODE: u64 = 1;
pub(crate) const GRAPH_INITIALIZER: u64 = 5;
const GRAPH_INPUT: u64 = 11;
const GRAPH_OUTPUT: u64 = 12;
const GRAPH_VALUE_INFO: u64 = 13;
const NODE_INPUT: u64 = 1;
const NODE_OUTPUT: u64 = 2;
const NODE_OP_TYPE: u64 = 4;
const NODE_ATTRIBUTE: u64 = 5;
const ATTRIBUTE_NAME: u64 = 1;
const ATTRIBUTE_INT: u64 = 3;
const ATTRIBUTE_TENSOR: u64 = 5;
const ATTRIBUTE_TYPE: u64 = 20;
const ATTRIBUTE_TYPE_INT: u64 = 2;
/// Subgraphs and lists of tensors, graphs or types: nothing the exports use.
const ATTRIBUTE_UNSUPPORTED: [u64; 4] = [6, 10, 11, 22];
const TENSOR_DATA_TYPE: u64 = 2;
const TENSOR_NAME: u64 = 8;
pub(crate) const TENSOR_RAW_DATA: u64 = 9;
pub(crate) const TENSOR_EXTERNAL_DATA: u64 = 13;
const FLOAT: u64 = 1;
const FLOAT16: u64 = 10;

/// Rewrites `model`, whose large weights are external.
pub(crate) fn compute_in_fp32(model: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(model.len() * 2);
    for field in fields(model)? {
        match field.bytes() {
            Some(bytes) if field.number == MODEL_GRAPH => {
                put_bytes(&mut out, MODEL_GRAPH, &graph(bytes)?);
            }
            _ => field.put(&mut out),
        }
    }
    Ok(out)
}

fn graph(graph: &[u8]) -> io::Result<Vec<u8>> {
    let all = fields(graph)?;
    let messages = |number| {
        all.iter()
            .filter(move |f| f.number == number)
            .filter_map(Field::bytes)
    };

    // The large fp16 weights, and among them those that are only looked up.
    let mut large = BTreeSet::new();
    for tensor in messages(GRAPH_INITIALIZER) {
        let tensor = fields(tensor)?;
        if is_fp16(&tensor) && tensor.iter().any(|f| f.number == TENSOR_EXTERNAL_DATA) {
            large.insert(text(&tensor, TENSOR_NAME));
        }
    }
    let mut looked_up: HashMap<&[u8], bool> = HashMap::new();
    for node in messages(GRAPH_NODE) {
        let node = fields(node)?;
        let gather = text(&node, NODE_OP_TYPE) == b"Gather";
        let inputs = node.iter().filter(|f| f.number == NODE_INPUT);
        for (at, name) in inputs.filter_map(Field::bytes).enumerate() {
            if large.contains(name) {
                *looked_up.entry(name).or_insert(true) &= gather && at == 0;
            }
        }
    }
    let table = |name: &[u8]| looked_up.get(name) == Some(&true);

    let mut out = Vec::new();
    for name in large.iter().filter(|name| !table(name)) {
        put_bytes(&mut out, GRAPH_NODE, &cast(&stored(name), name));
    }
    for field in &all {
        match (field.number, field.bytes()) {
            (GRAPH_NODE, Some(bytes)) => {
                let (node, lookup) = node(bytes, table)?;
                put_bytes(&mut out, GRAPH_NODE, &node);
                if let Some(output) = lookup {
                    put_bytes(&mut out, GRAPH_NODE, &cast(&stored(output), output));
                }
            }
            (GRAPH_INITIALIZER, Some(bytes)) => {
                let tensor = fields(bytes)?;
                let name = text(&tensor, TENSOR_NAME);
                if !large.contains(name) {
                    put_bytes(&mut out, GRAPH_INITIALIZER, &widened(bytes)?);
                } else if table(name) {
                    field.put(&mut out);
                } else {
                    let renamed = replaced(&tensor, TENSOR_NAME, &stored(name));
                    put_bytes(&mut out, GRAPH_INITIALIZER, &renamed);
                }
            }
            // The types onnxruntime would infer anyway, now wrong.
            (GRAPH_VALUE_INFO, _) => {}
            (GRAPH_INPUT | GRAPH_OUTPUT, Some(bytes)) if element_type(bytes)? == Some(FLOAT16) => {
                return Err(invalid("the model takes or returns fp16"));
            }
            _ => field.put(&mut out),
        }
    }
    Ok(out)
}

/// The node computing in fp32; and for a lookup in a table that stays fp16, the
/// name of the output that has to be converted.
fn node(bytes: &[u8], table: impl Fn(&[u8]) -> bool) -> io::Result<(Vec<u8>, Option<&[u8]>)> {
    let node = fields(bytes)?;
    let is_cast = text(&node, NODE_OP_TYPE) == b"Cast";
    let lookup = table(text(&node, NODE_INPUT)).then(|| text(&node, NODE_OUTPUT));
    let mut out = Vec::new();
    for field in &node {
        match (field.number, field.bytes(), lookup) {
            (NODE_ATTRIBUTE, Some(bytes), _) => {
                put_bytes(&mut out, NODE_ATTRIBUTE, &attribute(bytes, is_cast)?);
            }
            (NODE_OUTPUT, _, Some(output)) => put_bytes(&mut out, NODE_OUTPUT, &stored(output)),
            _ => field.put(&mut out),
        }
    }
    Ok((out, lookup))
}

fn attribute(bytes: &[u8], of_cast: bool) -> io::Result<Vec<u8>> {
    let attribute = fields(bytes)?;
    let target = of_cast && text(&attribute, ATTRIBUTE_NAME) == b"to";
    let mut out = Vec::new();
    for field in &attribute {
        match (field.number, field.bytes()) {
            (number, _) if ATTRIBUTE_UNSUPPORTED.contains(&number) => {
                return Err(invalid("the graph has nested graphs"));
            }
            (ATTRIBUTE_TENSOR, Some(tensor)) => {
                put_bytes(&mut out, ATTRIBUTE_TENSOR, &widened(tensor)?);
            }
            (ATTRIBUTE_INT, _) if target && field.varint() == Some(FLOAT16) => {
                put_number(&mut out, ATTRIBUTE_INT, FLOAT);
            }
            _ => field.put(&mut out),
        }
    }
    Ok(out)
}

/// A tensor with its values in fp32 if they were fp16, unchanged otherwise.
fn widened(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let tensor = fields(bytes)?;
    if !is_fp16(&tensor) {
        return Ok(bytes.to_vec());
    }
    let raw = tensor
        .iter()
        .find(|f| f.number == TENSOR_RAW_DATA)
        .and_then(Field::bytes)
        .ok_or_else(|| invalid("an fp16 constant without raw data"))?;
    let (values, _) = raw.as_chunks::<2>();
    let values: Vec<u8> = values
        .iter()
        .flat_map(|v| f16::from_le_bytes(*v).to_f32().to_le_bytes())
        .collect();
    let mut out = Vec::new();
    for field in &tensor {
        match field.number {
            TENSOR_DATA_TYPE => put_number(&mut out, TENSOR_DATA_TYPE, FLOAT),
            TENSOR_RAW_DATA => put_bytes(&mut out, TENSOR_RAW_DATA, &values),
            _ => field.put(&mut out),
        }
    }
    Ok(out)
}

fn cast(from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut target = Vec::new();
    put_bytes(&mut target, ATTRIBUTE_NAME, b"to");
    put_number(&mut target, ATTRIBUTE_INT, FLOAT);
    put_number(&mut target, ATTRIBUTE_TYPE, ATTRIBUTE_TYPE_INT);
    let mut node = Vec::new();
    put_bytes(&mut node, NODE_INPUT, from);
    put_bytes(&mut node, NODE_OUTPUT, to);
    put_bytes(&mut node, NODE_OP_TYPE, b"Cast");
    put_bytes(&mut node, NODE_ATTRIBUTE, &target);
    node
}

/// What the fp16 form of the value `name` is called.
fn stored(name: &[u8]) -> Vec<u8> {
    [name, b"/stored_fp16"].concat()
}

fn is_fp16(tensor: &[Field]) -> bool {
    tensor
        .iter()
        .any(|f| f.number == TENSOR_DATA_TYPE && f.varint() == Some(FLOAT16))
}

/// The first field with this number, as a name; empty when there is none.
fn text<'a>(message: &[Field<'a>], number: u64) -> &'a [u8] {
    message
        .iter()
        .find(|f| f.number == number)
        .and_then(Field::bytes)
        .unwrap_or_default()
}

fn replaced(message: &[Field], number: u64, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in message {
        if field.number == number {
            put_bytes(&mut out, number, value);
        } else {
            field.put(&mut out);
        }
    }
    out
}

/// ValueInfoProto.type.tensor_type.elem_type
fn element_type(value_info: &[u8]) -> io::Result<Option<u64>> {
    let kind = fields(value_info)?;
    let kind = fields(text(&kind, 2))?;
    let tensor = fields(text(&kind, 1))?;
    Ok(tensor
        .iter()
        .find(|f| f.number == 1)
        .and_then(Field::varint))
}
