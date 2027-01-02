//! The little of protobuf's wire format that rewriting an ONNX graph takes.

use std::io;

pub(crate) const VARINT: u64 = 0;
pub(crate) const FIXED64: u64 = 1;
pub(crate) const BYTES: u64 = 2;
pub(crate) const FIXED32: u64 = 5;

/// One field of a message, in the order of the file.
#[derive(Clone, Copy)]
pub(crate) struct Field<'a> {
    pub(crate) number: u64,
    pub(crate) value: Value<'a>,
}

#[derive(Clone, Copy)]
pub(crate) enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    /// Four or eight bytes, which ONNX uses for floating point numbers.
    Fixed(&'a [u8]),
}

impl<'a> Field<'a> {
    pub(crate) fn bytes(&self) -> Option<&'a [u8]> {
        match self.value {
            Value::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub(crate) fn varint(&self) -> Option<u64> {
        match self.value {
            Value::Varint(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        match self.value {
            Value::Varint(value) => put_number(out, self.number, value),
            Value::Bytes(bytes) => put_bytes(out, self.number, bytes),
            Value::Fixed(bytes) => {
                let wire = if bytes.len() == 8 { FIXED64 } else { FIXED32 };
                put_varint(out, self.number << 3 | wire);
                out.extend_from_slice(bytes);
            }
        }
    }
}

/// The fields of a message that is in memory.
pub(crate) fn fields(mut message: &[u8]) -> io::Result<Vec<Field<'_>>> {
    let mut fields = Vec::new();
    while !message.is_empty() {
        let tag = varint(&mut message)?;
        let value = match tag & 7 {
            VARINT => Value::Varint(varint(&mut message)?),
            FIXED64 => Value::Fixed(take(&mut message, 8)?),
            FIXED32 => Value::Fixed(take(&mut message, 4)?),
            BYTES => {
                let length = varint(&mut message)?;
                Value::Bytes(take(&mut message, length)?)
            }
            _ => return Err(invalid("not an ONNX file")),
        };
        fields.push(Field {
            number: tag >> 3,
            value,
        });
    }
    Ok(fields)
}

fn take<'a>(message: &mut &'a [u8], length: u64) -> io::Result<&'a [u8]> {
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    let (head, rest) = message
        .split_at_checked(length)
        .ok_or_else(|| invalid("a field runs past its message"))?;
    *message = rest;
    Ok(head)
}

pub(crate) fn varint(reader: &mut impl io::Read) -> io::Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        value |= u64::from(byte[0] & 0x7f) << shift;
        if byte[0] & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(invalid("a number is too long"))
}

pub(crate) fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

pub(crate) fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub(crate) fn put_number(out: &mut Vec<u8>, field: u64, value: u64) {
    put_varint(out, field << 3 | VARINT);
    put_varint(out, value);
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_varint(out, field << 3 | BYTES);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}
