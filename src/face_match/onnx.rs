use std::collections::HashMap;

use super::Error;
use super::graph::{Attribute, Graph, Node};
use super::ops::Tensor;

const MODEL_GRAPH_FIELD: u64 = 7;
const GRAPH_NODE_FIELD: u64 = 1;
const GRAPH_INITIALIZER_FIELD: u64 = 5;
const GRAPH_OUTPUT_FIELD: u64 = 12;
const NODE_INPUT_FIELD: u64 = 1;
const NODE_OUTPUT_FIELD: u64 = 2;
const NODE_OPERATOR_FIELD: u64 = 4;
const NODE_ATTRIBUTE_FIELD: u64 = 5;
const ATTRIBUTE_NAME_FIELD: u64 = 1;
const ATTRIBUTE_NUMBER_FIELD: u64 = 2;
const ATTRIBUTE_INTEGER_FIELD: u64 = 3;
const ATTRIBUTE_TEXT_FIELD: u64 = 4;
const ATTRIBUTE_INTEGERS_FIELD: u64 = 8;
const TENSOR_DIMENSION_FIELD: u64 = 1;
const TENSOR_TYPE_FIELD: u64 = 2;
const TENSOR_FLOATS_FIELD: u64 = 4;
const TENSOR_NAME_FIELD: u64 = 8;
const TENSOR_RAW_FIELD: u64 = 9;
const VALUE_NAME_FIELD: u64 = 1;
const FLOAT_TYPE: u64 = 1;
const INTEGER_TYPE: u64 = 7;
const MAX_DIMENSION: i64 = 1 << 24;
const MAX_FIELD_NUMBER: u64 = (1 << 29) - 1;
const MAX_VARINT_BYTES: usize = 10;

pub(super) type Weights = HashMap<String, Tensor>;

struct WireField<'a> {
    number: u64,
    scalar: u64,
    payload: Option<&'a [u8]>,
}

impl<'a> WireField<'a> {
    fn bytes(&self) -> &'a [u8] {
        self.payload.unwrap_or_default()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }
}

fn take<'a>(message: &mut &'a [u8], count: u64) -> Result<&'a [u8], Error> {
    let count = usize::try_from(count).map_err(|_| Error::ModelFormat)?;
    let (taken, rest) = message.split_at_checked(count).ok_or(Error::ModelFormat)?;
    *message = rest;
    Ok(taken)
}

fn varint(message: &mut &[u8]) -> Result<u64, Error> {
    let mut value = 0u64;
    for index in 0..MAX_VARINT_BYTES {
        let byte = take(message, 1)?[0];
        if index == MAX_VARINT_BYTES - 1 && byte > 1 {
            break;
        }
        value |= u64::from(byte & 0x7F) << (7 * index);
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(Error::ModelFormat)
}

fn little_endian(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0, |value, &byte| value << 8 | u64::from(byte))
}

fn each_field<'a>(
    mut message: &'a [u8],
    mut visit: impl FnMut(WireField<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
    while !message.is_empty() {
        let tag = varint(&mut message)?;
        let number = tag >> 3;
        if number == 0 || number > MAX_FIELD_NUMBER {
            return Err(Error::ModelFormat);
        }
        let mut field = WireField {
            number,
            scalar: 0,
            payload: None,
        };
        match tag & 7 {
            0 => field.scalar = varint(&mut message)?,
            1 => field.scalar = little_endian(take(&mut message, 8)?),
            2 => {
                let length = varint(&mut message)?;
                field.payload = Some(take(&mut message, length)?);
            }
            5 => field.scalar = little_endian(take(&mut message, 4)?),
            _ => return Err(Error::ModelFormat),
        }
        visit(field)?;
    }
    Ok(())
}

fn integers_in(field: &WireField<'_>) -> Result<Vec<i64>, Error> {
    let Some(mut rest) = field.payload else {
        return Ok(vec![field.scalar as i64]);
    };
    let mut values = Vec::new();
    while !rest.is_empty() {
        values.push(varint(&mut rest)? as i64);
    }
    Ok(values)
}

pub(super) fn parse_model(model: &[u8]) -> Result<Graph, Error> {
    let mut parsed = Graph::default();
    each_field(model, |field| {
        if field.number != MODEL_GRAPH_FIELD {
            return Ok(());
        }
        each_field(field.bytes(), |inner| add_field(&mut parsed, &inner))
    })?;
    if parsed.nodes.is_empty() || parsed.outputs.is_empty() {
        return Err(Error::ModelFormat);
    }
    Ok(parsed)
}

fn add_field(parsed: &mut Graph, field: &WireField<'_>) -> Result<(), Error> {
    match field.number {
        GRAPH_NODE_FIELD => parsed.nodes.push(parse_node(field.bytes())?),
        GRAPH_INITIALIZER_FIELD => add_initializer(parsed, field.bytes())?,
        GRAPH_OUTPUT_FIELD => each_field(field.bytes(), |value| {
            if value.number == VALUE_NAME_FIELD {
                parsed.outputs.push(value.text());
            }
            Ok(())
        })?,
        _ => {}
    }
    Ok(())
}

fn parse_node(message: &[u8]) -> Result<Node, Error> {
    let mut step = Node::default();
    each_field(message, |field| {
        match field.number {
            NODE_INPUT_FIELD => step.inputs.push(field.text()),
            NODE_OUTPUT_FIELD => step.outputs.push(field.text()),
            NODE_OPERATOR_FIELD => step.operator = field.text(),
            NODE_ATTRIBUTE_FIELD => {
                let (name, value) = parse_attribute(field.bytes())?;
                step.attributes.insert(name, value);
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(step)
}

fn parse_attribute(message: &[u8]) -> Result<(String, Attribute), Error> {
    let mut name = String::new();
    let mut value = Attribute::default();
    each_field(message, |field| {
        match field.number {
            ATTRIBUTE_NAME_FIELD => name = field.text(),
            ATTRIBUTE_NUMBER_FIELD => value.number = f32::from_bits(field.scalar as u32),
            ATTRIBUTE_INTEGER_FIELD => value.integer = field.scalar as i64,
            ATTRIBUTE_TEXT_FIELD => value.text = field.text(),
            ATTRIBUTE_INTEGERS_FIELD => value.list.extend(integers_in(&field)?),
            _ => {}
        }
        Ok(())
    })?;
    Ok((name, value))
}

fn add_initializer(parsed: &mut Graph, message: &[u8]) -> Result<(), Error> {
    let mut name = String::new();
    let mut kind = 0;
    let mut shape = Vec::new();
    let mut raw = Vec::new();
    each_field(message, |field| {
        match field.number {
            TENSOR_DIMENSION_FIELD => {
                for value in integers_in(&field)? {
                    if !(0..=MAX_DIMENSION).contains(&value) {
                        return Err(Error::ModelFormat);
                    }
                    shape.push(value as usize);
                }
            }
            TENSOR_TYPE_FIELD => kind = field.scalar,
            TENSOR_NAME_FIELD => name = field.text(),
            TENSOR_RAW_FIELD | TENSOR_FLOATS_FIELD => match field.payload {
                Some(payload) => raw.extend_from_slice(payload),
                None => raw.extend_from_slice(&(field.scalar as u32).to_le_bytes()),
            },
            _ => {}
        }
        Ok(())
    })?;
    let count = shape
        .iter()
        .try_fold(1usize, |size, &dimension| size.checked_mul(dimension));
    let holds = |width: usize| count.and_then(|count| count.checked_mul(width)) == Some(raw.len());
    if kind == FLOAT_TYPE && holds(4) {
        let values = raw
            .chunks_exact(4)
            .map(|chunk| f32::from_bits(little_endian(chunk) as u32))
            .collect();
        parsed.weights.insert(name, Tensor::new(shape, values));
    } else if kind == INTEGER_TYPE && holds(8) {
        let values = raw
            .chunks_exact(8)
            .map(|chunk| usize::try_from(little_endian(chunk) as i64).unwrap_or(0))
            .collect();
        parsed
            .integers
            .insert(name, Tensor::new(values, Vec::new()));
    } else {
        return Err(Error::ModelContent(format!("weight {name:?}")));
    }
    Ok(())
}
