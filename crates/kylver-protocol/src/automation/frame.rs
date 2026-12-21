// SPDX-License-Identifier: MIT

use std::fmt;
use std::io::{self, BufRead, Read, Write};

use serde::de::{DeserializeOwned, Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("automation I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("automation frame exceeds byte limit")]
    TooLarge,
    #[error("malformed automation frame")]
    Malformed,
}

pub fn read_frame<T: DeserializeOwned>(
    reader: &mut (impl BufRead + ?Sized),
    limit: usize,
) -> Result<Option<T>, FrameError> {
    let mut line = Vec::new();
    reader
        .take(limit.saturating_add(1) as u64)
        .read_until(b'\n', &mut line)?;
    if line.len() > limit {
        return Err(FrameError::TooLarge);
    }
    if !line.ends_with(b"\n") {
        return Ok(None);
    }
    T::deserialize(strict_object(&line)?)
        .map(Some)
        .map_err(|_| FrameError::Malformed)
}

fn strict_object(line: &[u8]) -> Result<Value, FrameError> {
    let StrictJson(value) = serde_json::from_slice(line).map_err(|_| FrameError::Malformed)?;
    if !value.is_object() {
        return Err(FrameError::Malformed);
    }
    Ok(value)
}

pub fn write_frame(
    writer: &mut (impl Write + ?Sized),
    value: &(impl Serialize + ?Sized),
    limit: usize,
) -> Result<(), FrameError> {
    let mut frame = FrameBuffer {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut frame, value).map_err(|error| {
        if error.is_io() {
            FrameError::TooLarge
        } else {
            FrameError::Malformed
        }
    })?;
    // A flattened payload can otherwise shadow envelope fields on serialization.
    strict_object(&frame.bytes)?;
    frame.bytes.push(b'\n');
    writer.write_all(&frame.bytes)?;
    writer.flush()?;
    Ok(())
}

struct FrameBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for FrameBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // Reserve one byte for the newline before exposing any output.
        if bytes.len() >= self.limit - self.bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Reject duplicate keys before serde_json::Value can silently overwrite a guard or target.
struct StrictJson(Value);

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictVisitor)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = StrictJson;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JSON with unique object keys")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<StrictJson, A::Error> {
        let mut map = Map::new();
        while let Some((key, StrictJson(value))) = input.next_entry::<String, StrictJson>()? {
            if map.insert(key, value).is_some() {
                return Err(A::Error::custom("duplicate field"));
            }
        }
        Ok(StrictJson(Value::Object(map)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut input: A) -> Result<StrictJson, A::Error> {
        let mut seq = Vec::new();
        while let Some(StrictJson(value)) = input.next_element()? {
            seq.push(value);
        }
        Ok(StrictJson(Value::Array(seq)))
    }

    fn visit_unit<E>(self) -> Result<StrictJson, E> {
        Ok(StrictJson(Value::Null))
    }

    fn visit_bool<E>(self, v: bool) -> Result<StrictJson, E> {
        Ok(StrictJson(v.into()))
    }

    fn visit_i64<E>(self, v: i64) -> Result<StrictJson, E> {
        Ok(StrictJson(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<StrictJson, E> {
        Ok(StrictJson(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<StrictJson, E> {
        Ok(StrictJson(v.into()))
    }

    fn visit_str<E>(self, v: &str) -> Result<StrictJson, E> {
        Ok(StrictJson(v.into()))
    }
}
